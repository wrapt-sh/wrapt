//! The signal rules, routing, the daily cap, the Inbox notices and the rule settings (CC5 C1, C2,
//! D6, D7). Facts go through the feed like a provider's consumer would send them; the delivery,
//! resolve and daily jobs run on the manual clock.

use std::sync::Arc;

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::principal::DataClass;
use wrapt_core::time::Clock;
use wrapt_crm_api::{CompanyFact, CrmError, FeedOutcome, SignalFeed};
use wrapt_identity::GrantTarget;
use wrapt_shell_api::{InboxClass, Lifecycle};

use crate::support::{Fx, admin, cmd, member, user};

const DOMAIN: &str = "kestrel-robotics.example";
const NAME: &str = "Kestrel Robotics";

pub(crate) fn feed(fx: &Fx) -> Arc<dyn SignalFeed> {
    wrapt_crm::signal_feed(fx.deps.clone())
}

pub(crate) fn at(fx: &Fx, when: &str) {
    fx.clock.set(when.parse().unwrap());
}

pub(crate) fn id() -> Value {
    json!({"event_id": Uuid::now_v7()})
}

pub(crate) fn by_domain() -> Value {
    json!({"domain": DOMAIN})
}

pub(crate) fn account(n: u32) -> Value {
    json!({"namespace": "quince", "account_id": format!("ws-{n}")})
}

/// One company at `stage`, owned (deal owner) by user `owner`, with a primary domain.
pub(crate) async fn world(stage: &str, owner: Option<u128>) -> (Fx, Uuid) {
    let fx = Fx::new().await;
    let mut deal = json!({"stage": stage});
    if let Some(owner) = owner {
        deal["owner_id"] = json!(user(owner));
    }
    let company = fx
        .service
        .create_company(
            &fx.cx(member(1)),
            cmd(json!({"name": NAME, "website": DOMAIN, "deal": deal})),
        )
        .await
        .unwrap();
    at(&fx, "2026-10-28T12:00:00Z");
    (fx, company.id.as_uuid())
}

pub(crate) async fn apply(fx: &Fx, fact: CompanyFact) -> FeedOutcome {
    feed(fx).apply(&fx.system_cx(), fact).await.unwrap()
}

pub(crate) fn buying(pages: &[&str], views: u32) -> CompanyFact {
    cmd(json!({
        "kind": "web_buying_signal", "fact_id": id(), "company": by_domain(),
        "detected_at": "2026-10-28T11:00:00Z", "pages": pages, "people": 2, "views": views,
        "period_days": 7, "source": "identified",
    }))
}

pub(crate) fn product_account(account: &Value, created: bool, at: &str) -> CompanyFact {
    cmd(json!({
        "kind": "product_account", "fact_id": id(), "account": account, "name": "Kestrel QA",
        "created": created, "admin_domains": [], "members": 3, "occurred_at": at,
    }))
}

pub(crate) fn health(account: &Value, to: &str, as_of: &str) -> CompanyFact {
    cmd(json!({
        "kind": "product_health", "fact_id": id(), "account": account, "to": to,
        "occurred_at": as_of, "as_of": as_of,
    }))
}

pub(crate) fn usage(account: &Value, date: &str, users: u32, as_of: &str) -> CompanyFact {
    cmd(json!({
        "kind": "product_usage", "fact_id": id(), "account": account, "date": date,
        "active_users_7d": users, "as_of": as_of,
    }))
}

pub(crate) fn customer(ref_: &str, mrr: i64, status: &str, as_of: &str) -> CompanyFact {
    cmd(json!({
        "kind": "revenue_customer", "fact_id": id(), "source": {"id": "quince", "label": "Quince"},
        "customer_ref": ref_, "company": by_domain(), "currency": "USD", "mrr_cents": mrr,
        "plan": "Business", "billing_interval": "month", "seats": 150, "status": status,
        "paying_since": "2025-03-01", "as_of": as_of,
    }))
}

pub(crate) fn movement(
    movement_id: &str,
    kind: &str,
    delta: i64,
    inferred: bool,
    restated: bool,
) -> CompanyFact {
    cmd(json!({
        "kind": "revenue_movement", "fact_id": id(), "movement_id": movement_id,
        "source": {"id": "quince", "label": "Quince"}, "customer_ref": "cus_1", "company": by_domain(),
        "movement_type": kind, "mrr_delta_cents": delta, "mrr_before_cents": 45000,
        "mrr_after_cents": 45000 + delta, "currency": "USD",
        "effective_at": "2026-10-28T10:00:00Z", "inferred": inferred, "restated": restated,
        "detail": null, "as_of": if restated { "2026-10-28T11:30:00Z" } else { "2026-10-28T11:00:00Z" },
    }))
}

pub(crate) fn exposure(n: i64) -> CompanyFact {
    cmd(json!({
        "kind": "ab_exposure", "fact_id": id(), "company": by_domain(),
        "experiment": {"ref": format!("AB-{n}"), "id": Uuid::now_v7(), "title": "Pricing page"},
        "variant": "b", "date": "2026-10-28", "units": 12, "as_of": "2026-10-28T11:00:00Z",
    }))
}

pub(crate) fn decision(n: i64) -> CompanyFact {
    cmd(json!({
        "kind": "ab_decision", "fact_id": {"event_id": Uuid::now_v7(), "part": "c"},
        "company": by_domain(),
        "experiment": {"ref": format!("AB-{n}"), "id": Uuid::now_v7(), "title": "Pricing page"},
        "decision": "ship", "variant": "b", "occurred_at": "2026-10-28T11:00:00Z",
    }))
}

/// An account the CRM knows and links to the company (a manual link: automatic linking is a later
/// group), so product facts resolve through it.
pub(crate) async fn linked_account(fx: &Fx, company: Uuid, n: u32) -> Value {
    let account = account(n);
    sqlx::query("INSERT INTO crm.company_account (namespace, account_id, company_id, link_source, status, linked_at, updated_at) VALUES ($1, $2, $3, 'manual', 'linked', now(), now())")
        .bind(account["namespace"].as_str())
        .bind(account["account_id"].as_str())
        .bind(company)
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(
        apply(fx, product_account(&account, false, "2026-10-01T00:00:00Z")).await,
        FeedOutcome::Applied
    );
    account
}

pub(crate) struct Fired {
    id: Uuid,
    kind: String,
    rule: String,
    severity: String,
    dedupe: String,
    payload: Value,
}

pub(crate) async fn fired(fx: &Fx) -> Vec<Fired> {
    sqlx::query("SELECT id, kind, signal_rule_key, severity, dedupe_key, payload FROM crm.timeline_item WHERE signal_rule_key IS NOT NULL ORDER BY occurred_at, id")
        .fetch_all(fx.test.admin())
        .await
        .unwrap()
        .iter()
        .map(|r| Fired {
            id: r.get("id"),
            kind: r.get("kind"),
            rule: r.get("signal_rule_key"),
            severity: r.get("severity"),
            dedupe: r.get("dedupe_key"),
            payload: r.get("payload"),
        })
        .collect()
}

pub(crate) async fn rules(fx: &Fx, rule: &str) -> Vec<Fired> {
    fired(fx)
        .await
        .into_iter()
        .filter(|f| f.rule == rule)
        .collect()
}

pub(crate) async fn plain(fx: &Fx, kind: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM crm.timeline_item WHERE kind = $1 AND signal_rule_key IS NULL",
    )
    .bind(kind)
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

pub(crate) async fn set_rule(fx: &Fx, rule: &str, sql_set: &str) {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE crm.signal_rule SET {sql_set} WHERE key = $1"
    )))
    .bind(rule)
    .execute(fx.test.admin())
    .await
    .unwrap();
}

pub(crate) async fn no_cooldown(fx: &Fx) {
    sqlx::query("UPDATE crm.signal_rule SET cooldown_days = 0")
        .execute(fx.test.admin())
        .await
        .unwrap();
}

// ------------------------------------------------------------------------------- C1: the rules

#[tokio::test]
async fn a_buying_signal_becomes_a_notify_signal_item() {
    let (fx, company) = world("inbound", Some(2)).await;
    assert_eq!(
        apply(&fx, buying(&["/pricing"], 3)).await,
        FeedOutcome::Applied
    );
    let rows = fired(&fx).await;
    assert_eq!(rows.len(), 1);
    let f = &rows[0];
    assert_eq!(
        (f.kind.as_str(), f.rule.as_str(), f.severity.as_str()),
        ("signal", "web_buying_signal", "notify")
    );
    assert!(
        f.dedupe
            .starts_with(&format!("signal:web_buying_signal:{company}:")),
        "{}",
        f.dedupe
    );
    assert_eq!(f.payload["rule"], "web_buying_signal");
    let fires: i64 = fx.scalar("SELECT count(*) FROM crm.signal_fire").await;
    assert_eq!(fires, 1);
}

#[tokio::test]
async fn an_account_created_fires_only_when_it_links_to_a_company() {
    let (fx, company) = world("inbound", Some(2)).await;
    // Not linked: the account is recorded, nothing fires.
    apply(
        &fx,
        product_account(&account(1), true, "2026-10-28T09:00:00Z"),
    )
    .await;
    assert!(fired(&fx).await.is_empty());
    // Linked before the fact and created: fires, as notify, naming the workspace.
    sqlx::query("INSERT INTO crm.company_account (namespace, account_id, company_id, link_source, status, linked_at, updated_at) VALUES ('quince', 'ws-2', $1, 'manual', 'linked', now(), now())")
        .bind(company)
        .execute(fx.test.admin())
        .await
        .unwrap();
    apply(
        &fx,
        product_account(&account(2), true, "2026-10-28T09:00:00Z"),
    )
    .await;
    let rows = rules(&fx, "product_account_created").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].severity, "notify");
    assert_eq!(rows[0].payload["account_name"], "Kestrel QA");
    // An update of an already linked account is not a creation.
    set_rule(&fx, "product_account_created", "cooldown_days = 0").await;
    sqlx::query("INSERT INTO crm.company_account (namespace, account_id, company_id, link_source, status, linked_at, updated_at) VALUES ('quince', 'ws-3', $1, 'manual', 'linked', now(), now())")
        .bind(company)
        .execute(fx.test.admin())
        .await
        .unwrap();
    apply(
        &fx,
        product_account(&account(3), false, "2026-10-28T09:00:00Z"),
    )
    .await;
    assert_eq!(rules(&fx, "product_account_created").await.len(), 1);
}

#[tokio::test]
async fn a_health_drop_needs_a_transition_into_a_state_and_a_paying_or_pilot_company() {
    // A pilot company: healthy to at risk fires; at risk to dormant (already in the set) does not.
    let (fx, company) = world("pilot", Some(2)).await;
    no_cooldown(&fx).await;
    let ws = linked_account(&fx, company, 1).await;
    apply(&fx, health(&ws, "healthy", "2026-10-28T08:00:00Z")).await;
    assert!(
        fired(&fx).await.is_empty(),
        "a recovery is state, not a signal"
    );
    apply(&fx, health(&ws, "at_risk", "2026-10-28T09:00:00Z")).await;
    let rows = rules(&fx, "product_health_dropped").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].payload["to"], "at_risk");
    apply(&fx, health(&ws, "dormant", "2026-10-28T10:00:00Z")).await;
    assert_eq!(rules(&fx, "product_health_dropped").await.len(), 1);
    // Back to healthy, then down again: a new transition fires.
    apply(&fx, health(&ws, "healthy", "2026-10-28T11:00:00Z")).await;
    apply(&fx, health(&ws, "dormant", "2026-10-28T12:00:00Z")).await;
    assert_eq!(rules(&fx, "product_health_dropped").await.len(), 2);

    // Outside the configured stage and not paying: nothing fires.
    let (fx, company) = world("inbound", Some(2)).await;
    let ws = linked_account(&fx, company, 1).await;
    apply(&fx, health(&ws, "at_risk", "2026-10-28T09:00:00Z")).await;
    assert!(rules(&fx, "product_health_dropped").await.is_empty());
    // A paying customer qualifies on its own.
    apply(
        &fx,
        customer("cus_1", 45000, "paying", "2026-10-28T09:30:00Z"),
    )
    .await;
    apply(&fx, health(&ws, "healthy", "2026-10-28T10:00:00Z")).await;
    apply(&fx, health(&ws, "dormant", "2026-10-28T11:00:00Z")).await;
    assert_eq!(rules(&fx, "product_health_dropped").await.len(), 1);
}

#[tokio::test]
async fn revenue_movements_notify_at_the_threshold_and_stay_info_otherwise() {
    let (fx, _) = world("inbound", Some(2)).await;
    no_cooldown(&fx).await;
    for (name, kind, delta, inferred) in [
        ("m-1", "contraction", -20000, false),
        ("m-2", "contraction", -19999, false),
        ("m-3", "expansion", 5000, false),
        ("m-4", "churn", -25000, true),
        ("m-5", "new", 9000, false),
    ] {
        apply(&fx, movement(name, kind, delta, inferred, false)).await;
    }
    let rows = rules(&fx, "revenue_movement").await;
    let severities: Vec<&str> = rows.iter().map(|r| r.severity.as_str()).collect();
    assert_eq!(severities, ["notify", "info", "info", "notify", "info"]);
    // The item is marked, not duplicated, and keeps its class.
    assert!(rows.iter().all(|r| r.kind == "revenue.movement"));
    let classes: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT data_class FROM crm.timeline_item WHERE kind = 'revenue.movement'",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert!(classes.iter().all(|c| c.as_deref() == Some("revenue")));
}

#[tokio::test]
async fn a_restated_movement_never_fires() {
    let (fx, _) = world("inbound", Some(2)).await;
    apply(&fx, movement("m-1", "contraction", -30000, false, true)).await;
    assert!(fired(&fx).await.is_empty());
    assert_eq!(plain(&fx, "revenue.movement").await, 1);
    // A restatement of a movement that fired does not fire again.
    set_rule(&fx, "revenue_movement", "cooldown_days = 0").await;
    apply(&fx, movement("m-2", "contraction", -30000, false, false)).await;
    apply(&fx, movement("m-2", "contraction", -31000, false, true)).await;
    assert_eq!(rules(&fx, "revenue_movement").await.len(), 1);
}

#[tokio::test]
async fn experiment_exposures_and_decisions_are_info_signals() {
    let (fx, _) = world("inbound", Some(2)).await;
    apply(&fx, exposure(7)).await;
    apply(&fx, decision(7)).await;
    let ab: Vec<(String, String)> = fired(&fx)
        .await
        .into_iter()
        .map(|f| (f.rule, f.severity))
        .collect();
    assert_eq!(
        ab,
        [
            ("ab_exposure".to_owned(), "info".to_owned()),
            ("ab_decision".to_owned(), "info".to_owned())
        ]
    );
    // Info signals raise nothing in the Inbox.
    fx.run_jobs(false).await;
    assert!(fx.inbox.raised.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_second_firing_within_the_cooldown_is_suppressed_and_fires_again_after_seven_days() {
    let (fx, _) = world("inbound", Some(2)).await;
    apply(&fx, buying(&["/pricing"], 3)).await;
    apply(&fx, buying(&["/docs"], 5)).await;
    assert_eq!(rules(&fx, "web_buying_signal").await.len(), 1);
    // A provider-detected signal in cooldown is not written at all.
    let items: i64 = fx
        .scalar("SELECT count(*) FROM crm.timeline_item WHERE kind = 'signal'")
        .await;
    assert_eq!(items, 1);
    at(&fx, "2026-11-03T11:59:00Z");
    apply(&fx, buying(&["/docs"], 6)).await;
    assert_eq!(rules(&fx, "web_buying_signal").await.len(), 1);
    at(&fx, "2026-11-04T12:00:00Z");
    apply(&fx, buying(&["/docs"], 7)).await;
    assert_eq!(rules(&fx, "web_buying_signal").await.len(), 2);

    // A plain item that is in cooldown stays plain (revenue).
    apply(&fx, movement("m-1", "contraction", -30000, false, false)).await;
    apply(&fx, movement("m-2", "contraction", -30000, false, false)).await;
    assert_eq!(rules(&fx, "revenue_movement").await.len(), 1);
    assert_eq!(plain(&fx, "revenue.movement").await, 1);
}

#[tokio::test]
async fn only_notify_firings_take_and_respect_the_cooldown() {
    let (fx, _) = world("inbound", Some(2)).await;
    // An info expansion does not take the cooldown ...
    apply(&fx, movement("m-1", "expansion", 20000, false, false)).await;
    at(&fx, "2026-10-30T12:00:00Z");
    // ... so a notify churn two days later fires.
    apply(&fx, movement("m-2", "churn", -30000, false, false)).await;
    let sev: Vec<String> = rules(&fx, "revenue_movement")
        .await
        .into_iter()
        .map(|f| f.severity)
        .collect();
    assert_eq!(sev, ["info", "notify"]);
    // A second notify churn within 7 days is suppressed and stays a plain item.
    at(&fx, "2026-11-01T12:00:00Z");
    apply(&fx, movement("m-3", "churn", -30000, false, false)).await;
    assert_eq!(rules(&fx, "revenue_movement").await.len(), 2);
    assert_eq!(plain(&fx, "revenue.movement").await, 1);
    // Info firings are not blocked by that cooldown.
    apply(&fx, movement("m-4", "expansion", 20000, false, false)).await;
    assert_eq!(rules(&fx, "revenue_movement").await.len(), 3);
}

#[tokio::test]
async fn a_disabled_rule_never_fires() {
    let (fx, _) = world("inbound", Some(2)).await;
    set_rule(&fx, "web_buying_signal", "enabled = false").await;
    set_rule(&fx, "revenue_movement", "enabled = false").await;
    apply(&fx, buying(&["/pricing"], 3)).await;
    apply(&fx, movement("m-1", "contraction", -30000, false, false)).await;
    assert!(fired(&fx).await.is_empty());
    assert_eq!(plain(&fx, "revenue.movement").await, 1);
    let items: i64 = fx
        .scalar("SELECT count(*) FROM crm.timeline_item WHERE kind = 'signal'")
        .await;
    assert_eq!(items, 0);
}

#[tokio::test]
async fn a_hidden_company_gets_items_but_never_signals() {
    let (fx, _) = world("inbound", Some(2)).await;
    fx.service
        .update_company(
            &fx.cx(member(1)),
            "C-1",
            cmd(json!({"status": "hidden"})),
            None,
        )
        .await
        .unwrap();
    apply(&fx, buying(&["/pricing"], 3)).await;
    apply(&fx, movement("m-1", "contraction", -30000, false, false)).await;
    apply(&fx, exposure(7)).await;
    assert!(fired(&fx).await.is_empty());
    assert_eq!(plain(&fx, "revenue.movement").await, 1);
    assert_eq!(plain(&fx, "ab.exposure").await, 1);
    fx.run_jobs(false).await;
    assert!(fx.inbox.raised.lock().unwrap().is_empty());
}

// ---------------------------------------------------------------- C1: pilot activity (the daily job)

const D7: &str = "2026-10-20";
const D: &str = "2026-10-27";

/// Runs the daily job as of 06:00 UTC on 2026-10-28, so the day under test is 2026-10-27.
async fn daily(fx: &Fx) {
    at(fx, "2026-10-28T06:00:00Z");
    let report = fx.run_job("crm.signals_daily").await;
    assert_eq!(
        report.by_kind.get("crm.signals_daily"),
        Some(&1),
        "{report:?}"
    );
}

async fn week(fx: &Fx, account: &Value, previous: Option<u32>, current: Option<u32>) {
    if let Some(n) = previous {
        apply(fx, usage(account, D7, n, "2026-10-21T02:00:00Z")).await;
    }
    if let Some(n) = current {
        apply(fx, usage(account, D, n, "2026-10-28T02:00:00Z")).await;
    }
}

#[tokio::test]
async fn pilot_activity_drop_fires_at_forty_percent_for_a_pilot_deal() {
    let (fx, company) = world("pilot", Some(2)).await;
    let ws = linked_account(&fx, company, 1).await;
    week(&fx, &ws, Some(10), Some(6)).await;
    assert!(fired(&fx).await.is_empty(), "nothing fires per fact");
    daily(&fx).await;
    let rows = rules(&fx, "pilot_activity_drop").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, "signal");
    assert_eq!(rows[0].severity, "notify");
    assert_eq!(
        rows[0].dedupe,
        format!("signal:pilot_activity_drop:{company}:{D}")
    );
    assert_eq!(
        (
            rows[0].payload["previous"].as_i64(),
            rows[0].payload["current"].as_i64()
        ),
        (Some(10), Some(6))
    );
}

#[tokio::test]
async fn pilot_activity_drop_stays_quiet_below_the_threshold_or_a_small_base_or_outside_pilot() {
    // 10 to 7 is a 30% drop.
    let (fx, company) = world("pilot", Some(2)).await;
    let ws = linked_account(&fx, company, 1).await;
    week(&fx, &ws, Some(10), Some(7)).await;
    daily(&fx).await;
    assert!(fired(&fx).await.is_empty());
    // A previous of 4 is below min_previous.
    let (fx, company) = world("pilot", Some(2)).await;
    let ws = linked_account(&fx, company, 1).await;
    week(&fx, &ws, Some(4), Some(0)).await;
    daily(&fx).await;
    assert!(fired(&fx).await.is_empty());
    // A deal outside the configured stage.
    let (fx, company) = world("demo", Some(2)).await;
    let ws = linked_account(&fx, company, 1).await;
    week(&fx, &ws, Some(10), Some(2)).await;
    daily(&fx).await;
    assert!(fired(&fx).await.is_empty());
}

#[tokio::test]
async fn staggered_arrivals_of_a_day_do_not_cause_a_false_drop() {
    let (fx, company) = world("pilot", Some(2)).await;
    let (a, b) = (
        linked_account(&fx, company, 1).await,
        linked_account(&fx, company, 2).await,
    );
    // 5 + 5 a week ago; the first account's day arrives (5), the second's later (5).
    week(&fx, &a, Some(5), Some(5)).await;
    week(&fx, &b, Some(5), None).await;
    assert!(fired(&fx).await.is_empty());
    apply(&fx, usage(&b, D, 5, "2026-10-28T03:00:00Z")).await;
    daily(&fx).await;
    assert!(fired(&fx).await.is_empty());
}

#[tokio::test]
async fn an_account_missing_on_the_day_counts_zero_and_old_rereads_do_not_matter() {
    let (fx, company) = world("pilot", Some(2)).await;
    let ws = linked_account(&fx, company, 1).await;
    week(&fx, &ws, Some(10), None).await;
    // A re-read of an older day changes totals of that day, not the day under test.
    apply(&fx, usage(&ws, "2026-10-26", 99, "2026-10-28T03:00:00Z")).await;
    daily(&fx).await;
    let rows = rules(&fx, "pilot_activity_drop").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].payload["current"].as_i64(), Some(0));
    // The same day evaluated again (a restated fact, a second run) adds nothing.
    apply(&fx, usage(&ws, D, 10, "2026-10-28T07:00:00Z")).await;
    daily(&fx).await;
    assert_eq!(rules(&fx, "pilot_activity_drop").await.len(), 1);
}

// --------------------------------------------------------------------------- C2: routing and Inbox

async fn raised(fx: &Fx) -> Vec<wrapt_shell_api::InboxDraft> {
    fx.run_jobs(true).await;
    fx.inbox.raised.lock().unwrap().clone()
}

async fn signal_events(fx: &Fx) -> Vec<Value> {
    fx.events("crm.signal.fired")
        .await
        .iter()
        .map(|r| r.get("payload"))
        .collect()
}

#[tokio::test]
async fn the_deal_owner_gets_the_notice_quoting_the_signal() {
    let (fx, company) = world("inbound", Some(2)).await;
    apply(&fx, buying(&["/pricing"], 3)).await;
    let signal = fired(&fx).await.remove(0).id;
    let drafts = raised(&fx).await;
    assert_eq!(drafts.len(), 1);
    let d = &drafts[0];
    assert_eq!(d.type_id, "crm.signal");
    assert_eq!(d.recipients, [user(2)]);
    assert_eq!(d.title, format!("{NAME}: Read /pricing 3\u{d7} this week"));
    assert_eq!(
        d.subject_ref.as_ref().map(ToString::to_string).as_deref(),
        Some("C-1")
    );
    assert_eq!(d.dedupe_key.as_deref(), Some(signal.to_string().as_str()));
    // The event names the recipient, the rule and the text.
    let events = signal_events(&fx).await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["signal_id"], json!(signal));
    assert_eq!(events[0]["recipient"], json!(user(2)));
    assert_eq!(events[0]["rule"], "web_buying_signal");
    assert_eq!(events[0]["source"], "web");
    let _ = company;
}

#[tokio::test]
async fn the_recipient_falls_back_to_the_pipeline_lead_then_the_company_owner_then_nobody() {
    // An unowned open deal: the pipeline lead.
    let (fx, _) = world("inbound", None).await;
    sqlx::query("UPDATE crm.pipeline SET lead_user_id = $1")
        .bind(user(4).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    apply(&fx, buying(&["/pricing"], 3)).await;
    assert_eq!(raised(&fx).await[0].recipients, [user(4)]);

    // No open deal: the company owner.
    let (fx, _) = world("inbound", Some(2)).await;
    sqlx::query("UPDATE crm.deal SET status = 'lost', closed_at = now()")
        .execute(fx.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE crm.company SET owner_id = $1")
        .bind(user(5).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    apply(&fx, buying(&["/pricing"], 3)).await;
    assert_eq!(raised(&fx).await[0].recipients, [user(5)]);

    // No open deal and no owner: nobody; the signal still exists.
    sqlx::query("UPDATE crm.company SET owner_id = NULL")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let before = fx.inbox.raised.lock().unwrap().len();
    set_rule(&fx, "web_buying_signal", "cooldown_days = 0").await;
    apply(&fx, buying(&["/docs"], 4)).await;
    assert_eq!(raised(&fx).await.len(), before);
    assert_eq!(rules(&fx, "web_buying_signal").await.len(), 2);
    let events = signal_events(&fx).await;
    assert!(events.last().unwrap().get("recipient").is_none());
}

/// An administrator who signed in just now (grants need a recent sign-in).
fn fresh_admin(fx: &Fx) -> wrapt_core::Ctx {
    let mut p = admin(1);
    p.auth_time = Some(fx.clock.now());
    fx.cx(p)
}

async fn grant_revenue(fx: &Fx, n: u128) -> Uuid {
    fx.deps
        .identity
        .grant_data_class(
            &fresh_admin(fx),
            GrantTarget::User(user(n)),
            DataClass::Revenue,
            "fictional test grant",
            None,
        )
        .await
        .unwrap()
        .id
}

#[tokio::test]
async fn an_experiment_signal_event_reveals_nothing_of_the_experiment() {
    // CC5a review B1: the event sits under the company's ACL, which may be wider than the
    // experiment's, so it carries neither rule, severity nor text for A/B signals.
    let (fx, _) = world("inbound", Some(2)).await;
    apply(&fx, exposure(7)).await;
    apply(&fx, decision(7)).await;
    let events = signal_events(&fx).await;
    assert_eq!(events.len(), 2);
    for e in &events {
        for key in ["rule", "severity", "text"] {
            assert!(e.get(key).is_none(), "{key} in {e}");
        }
        assert_eq!(e["source"], "ab");
        let text = e.to_string();
        assert!(
            !text.contains("Pricing page") && !text.contains("ship"),
            "{text}"
        );
    }
}

#[tokio::test]
async fn a_revenue_signal_goes_only_to_a_holder_of_the_revenue_class_and_reveals_nothing() {
    let (fx, _) = world("inbound", Some(2)).await;
    no_cooldown(&fx).await;
    // The owner holds no revenue class: nobody is notified.
    apply(&fx, movement("m-1", "contraction", -30000, false, false)).await;
    assert!(raised(&fx).await.is_empty());
    let events = signal_events(&fx).await;
    assert!(events[0].get("recipient").is_none());

    // With the class, the owner is told that something happened, and nothing more.
    let grant = grant_revenue(&fx, 2).await;
    apply(&fx, movement("m-2", "contraction", -31000, false, false)).await;
    let drafts = raised(&fx).await;
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0].title, format!("{NAME}: new revenue signal"));
    for text in [&drafts[0].title, &drafts[0].body_md] {
        for word in ["contraction", "Contraction", "310", "MRR", "$"] {
            assert!(!text.contains(word), "{text}");
        }
    }
    let events = signal_events(&fx).await;
    let last = events.last().unwrap();
    assert_eq!(last["recipient"], json!(user(2)));
    assert_eq!(last["source"], "revenue");
    for key in ["rule", "severity", "text"] {
        assert!(last.get(key).is_none(), "{key}");
    }
    // Revoking the class later changes nothing about what the notice says.
    fx.deps
        .identity
        .revoke_grant(&fresh_admin(&fx), grant)
        .await
        .unwrap();
    apply(&fx, movement("m-3", "contraction", -32000, false, false)).await;
    assert_eq!(
        raised(&fx).await.len(),
        1,
        "no new notice without the class"
    );
}

#[tokio::test]
async fn revenue_signals_are_not_activity_and_event_payloads_validate() {
    let (fx, _) = world("inbound", Some(2)).await;
    grant_revenue(&fx, 2).await;
    apply(&fx, buying(&["/pricing"], 3)).await;
    apply(&fx, movement("m-1", "contraction", -30000, false, false)).await;
    let catalog = fx.events.catalog();
    let info = catalog
        .iter()
        .find(|i| i.event_type == "crm.signal.fired")
        .unwrap();
    assert!(!info.activity);
    let validator = jsonschema::validator_for(&info.versions[0].schema.clone().to_value()).unwrap();
    let payloads = signal_events(&fx).await;
    assert_eq!(payloads.len(), 2);
    for p in &payloads {
        assert!(validator.is_valid(p), "{p}");
    }
}

#[tokio::test]
async fn the_eleventh_notice_of_a_day_is_folded_into_one_item_and_the_next_day_starts_again() {
    let (fx, _) = world("inbound", Some(2)).await;
    no_cooldown(&fx).await;
    for n in 0..12 {
        apply(&fx, buying(&[&format!("/p{n}")], 3)).await;
    }
    let drafts = raised(&fx).await;
    let items: Vec<_> = drafts
        .iter()
        .filter(|d| d.type_id == "crm.signal")
        .collect();
    let folded: Vec<_> = drafts
        .iter()
        .filter(|d| d.type_id == "crm.signal_folded")
        .collect();
    assert_eq!(items.len(), 10);
    assert!(!folded.is_empty());
    assert!(
        folded
            .iter()
            .all(|d| d.dedupe_key.as_deref() == Some("folded:2026-10-28"))
    );
    assert_eq!(folded.last().unwrap().title, "2 more signals today");
    assert_eq!(folded.last().unwrap().recipients, [user(2)]);
    let counts: (i64, i64) = sqlx::query_as(
        "SELECT delivered, folded FROM crm.signal_delivery WHERE day = '2026-10-28'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(counts, (10, 2));
    // A thirteenth the same day still updates the one folded item.
    apply(&fx, buying(&["/p12"], 3)).await;
    let drafts = raised(&fx).await;
    let last = drafts
        .iter()
        .rev()
        .find(|d| d.type_id == "crm.signal_folded")
        .unwrap();
    assert_eq!(last.title, "3 more signals today");
    assert_eq!(last.dedupe_key.as_deref(), Some("folded:2026-10-28"));
    // The next UTC day starts at one.
    at(&fx, "2026-10-29T08:00:00Z");
    apply(&fx, buying(&["/next"], 3)).await;
    let drafts = raised(&fx).await;
    let newest = drafts.last().unwrap();
    assert_eq!(newest.type_id, "crm.signal");
    let counts: (i64, i64) = sqlx::query_as(
        "SELECT delivered, folded FROM crm.signal_delivery WHERE day = '2026-10-29'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(counts, (1, 0));
}

async fn acknowledge(fx: &Fx, signal: Uuid) {
    sqlx::query(
        "UPDATE crm.timeline_item SET acknowledged_at = $2, acknowledged_by = $3 WHERE id = $1",
    )
    .bind(signal)
    .bind(fx.clock.now())
    .bind(json!({"user_id": user(2)}))
    .execute(fx.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn a_signal_acknowledged_before_delivery_raises_no_notice() {
    let (fx, _) = world("inbound", Some(2)).await;
    apply(&fx, buying(&["/pricing"], 3)).await;
    let signal = fired(&fx).await.remove(0).id;
    acknowledge(&fx, signal).await;
    assert!(raised(&fx).await.is_empty());
}

#[tokio::test]
async fn a_signal_acknowledged_after_delivery_has_its_notice_resolved_and_a_failed_resolve_is_retried()
 {
    let (fx, _) = world("inbound", Some(2)).await;
    apply(&fx, buying(&["/pricing"], 3)).await;
    let signal = fired(&fx).await.remove(0).id;
    assert_eq!(raised(&fx).await.len(), 1);
    acknowledge(&fx, signal).await;
    fx.inbox
        .fail_resolve
        .store(1, std::sync::atomic::Ordering::SeqCst);
    let report = fx
        .run_job_with("crm.signal_resolve", &json!({"signal_id": signal}))
        .await;
    assert!(report.retried >= 1 && report.completed == 1, "{report:?}");
    let resolved = fx.inbox.resolved.lock().unwrap().clone();
    assert_eq!(resolved, [("crm.signal".to_owned(), signal.to_string())]);
}

#[test]
fn the_inbox_types_are_an_event_notice_and_an_undoable_folded_condition() {
    let specs = wrapt_crm::inbox_types();
    let by = |id: &str| specs.iter().find(|s| s.id == id).unwrap();
    let signal = by("crm.signal");
    assert_eq!(
        (signal.lifecycle, signal.class),
        (Lifecycle::Event, InboxClass::ActionItem)
    );
    assert!(signal.done_allowed);
    let folded = by("crm.signal_folded");
    assert_eq!(folded.lifecycle, Lifecycle::Condition);
    assert!(!folded.done_allowed);
}

// ------------------------------------------------------------------------------- the rule settings

#[tokio::test]
async fn the_rule_settings_are_listed_and_changed_by_an_administrator_with_checked_params() {
    let fx = Fx::new().await;
    let admin_cx = fx.cx(admin(1));
    let all = fx.service.signal_rules(&admin_cx).await.unwrap();
    assert_eq!(all.len(), 7);
    let pilot = all
        .iter()
        .find(|r| r.key.as_str() == "pilot_activity_drop")
        .unwrap();
    assert_eq!(pilot.params["drop_pct"], 40);

    // A member cannot read or change them.
    assert_eq!(
        fx.service
            .signal_rules(&fx.cx(member(2)))
            .await
            .unwrap_err(),
        CrmError::Forbidden
    );

    // A valid change bumps the version.
    let changed = fx
        .service
        .update_signal_rule(
            &admin_cx,
            pilot.key,
            cmd(json!({"params": {"drop_pct": 50, "min_previous": 8, "stage_keys": ["pilot", "demo"]}, "cooldown_days": 3})),
            Some(pilot.version),
        )
        .await
        .unwrap();
    assert_eq!(
        (changed.cooldown_days, changed.params["drop_pct"].as_i64()),
        (3, Some(50))
    );
    assert_ne!(changed.version, pilot.version);

    // A stale version is refused.
    let stale = fx
        .service
        .update_signal_rule(
            &admin_cx,
            pilot.key,
            cmd(json!({"enabled": false})),
            Some(pilot.version),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(stale, CrmError::VersionConflict { .. }),
        "{stale:?}"
    );

    // Bad params carry a pointer.
    for (params, pointer) in [
        (
            json!({"drop_pct": 0, "min_previous": 8, "stage_keys": ["pilot"]}),
            "/params/drop_pct",
        ),
        (
            json!({"drop_pct": 40, "min_previous": 8, "stage_keys": "pilot"}),
            "/params/stage_keys",
        ),
        (
            json!({"drop_pct": 40, "min_previous": 8, "stage_keys": ["pilot"], "extra": 1}),
            "/params/extra",
        ),
        (json!("text"), "/params"),
    ] {
        let e = fx
            .service
            .update_signal_rule(&admin_cx, pilot.key, cmd(json!({"params": params})), None)
            .await
            .unwrap_err();
        match e {
            CrmError::Invalid(errors) => {
                assert!(
                    errors.iter().any(|f| f.pointer == pointer),
                    "{pointer}: {errors:?}"
                );
            }
            other => panic!("{pointer}: {other:?}"),
        }
    }
    // A rule without parameters takes none.
    let e = fx
        .service
        .update_signal_rule(
            &admin_cx,
            "ab_exposure".parse().unwrap(),
            cmd(json!({"params": {"x": 1}})),
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(e, CrmError::Invalid(_)));
}
