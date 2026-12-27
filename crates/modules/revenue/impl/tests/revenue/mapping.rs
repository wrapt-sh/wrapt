//! The mapping projections and job (plan DT7c D16, tasks H1 and H2): `account_trait` and
//! `account_company` from their events, and `revenue.map_customers` with its precedence, its
//! conflict queue and its events. Needs `WRAPT_TEST_CLICKHOUSE_*` (the tests skip without it, and
//! fail under `CI`): the Stripe signals are read from the raw tables.

use std::sync::atomic::{AtomicI64, Ordering};

use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_analytics_api::events::{AccountCreatedV1, AccountFacts, AccountUpdatedV1};
use wrapt_core::refs::{ExternalRef, Ref};
use wrapt_crm_api::{
    CompanyAccountLinkedV1, CompanyAccountUnlinkedV1, CompanyDomainAddedV1, LinkSource, MatchRule,
};
use wrapt_events::{AclSnapshot, EventDraft, Subject};
use wrapt_revenue::CompanyInfo;
use wrapt_revenue::raw::columns::{FetchReason, Provenance, extract};
use wrapt_revenue::raw::{SourceRef, Table};

use crate::support::World;

pub(crate) const CUS: &str = "cus_DT7cMap01";
pub(crate) const CUS2: &str = "cus_DT7cMap02";

static TICK: AtomicI64 = AtomicI64::new(0);

/// A ready world: the module is on and a source `quince` names its workspace in the customer's
/// `workspace_id` metadata.
pub(crate) async fn setup(name: &str) -> Option<(World, SourceRef)> {
    let w = World::with_clickhouse(name).await?;
    w.gate(true).await;
    let source = w.bare_source("quince").await;
    sqlx::query("UPDATE revenue.source SET workspace_metadata_key = 'workspace_id' WHERE id = $1")
        .bind(source.id)
        .execute(w.test.admin())
        .await
        .unwrap();
    Some((w, source))
}

/// Writes one raw object (a newer `_fetched_at` than the previous write of the same call site).
pub(crate) async fn put(w: &World, source: &SourceRef, table: Table, payload: &Value) {
    let prov = Provenance {
        fetched_at_ms: w.clock_now().as_jiff().as_millisecond()
            + TICK.fetch_add(1, Ordering::SeqCst),
        reason: FetchReason::Webhook,
        event_id: String::new(),
        api_version: "2024-11-20.acacia".to_owned(),
    };
    let row = extract(table, &source.key, &payload.to_string(), &prov, false).unwrap();
    w.deps
        .writer()
        .write(&w.system_cx(), source, vec![row])
        .await
        .unwrap();
}

pub(crate) async fn customer(w: &World, source: &SourceRef, id: &str, extra: Value) {
    let mut c = json!({"id": id, "object": "customer", "created": 1_790_000_000,
                       "email": "billing@acme.example", "name": "Acme Robotics", "metadata": {}});
    for (k, v) in extra.as_object().unwrap() {
        c[k] = v.clone();
    }
    put(w, source, Table::Customers, &c).await;
}

pub(crate) async fn state(w: &World, source: &SourceRef, id: &str, mrr: i64) {
    sqlx::query(
        "INSERT INTO revenue.customer_state (source_id, stripe_customer_id, mrr_cents, status, currency, revision_at)
         VALUES ($1, $2, $3, 'paying', 'usd', $4)
         ON CONFLICT (source_id, stripe_customer_id) DO UPDATE SET mrr_cents = EXCLUDED.mrr_cents",
    )
    .bind(source.id)
    .bind(id)
    .bind(mrr)
    .bind(w.clock_now())
    .execute(w.test.admin())
    .await
    .unwrap();
}

pub(crate) async fn emit(
    w: &World,
    event_type: &str,
    module: &str,
    key: &str,
    id: Uuid,
    payload: &impl Serialize,
) {
    let cx = w.system_cx();
    let mut tx = wrapt_db::Tx::begin(&w.deps.db, wrapt_revenue::SCHEMA, &cx)
        .await
        .unwrap();
    let draft = EventDraft::new(
        event_type,
        Subject {
            reference: Ref::External(ExternalRef::new(module, key).unwrap()),
            id,
            version: None,
        },
        payload,
        AclSnapshot::org(),
    )
    .unwrap();
    w.events.emit_platform(&mut tx, draft).await.unwrap();
    tx.commit().await.unwrap();
}

fn facts(ns: &str, account: &str, stripe: Option<&str>, billing: Option<&str>) -> AccountFacts {
    AccountFacts {
        namespace: ns.to_owned(),
        account_id: account.to_owned(),
        name: None,
        stripe_customer_id: stripe.map(str::to_owned),
        billing_source: billing.map(str::to_owned),
        members: Vec::new(),
    }
}

/// `product.account.created` (or `updated`) with the traits.
pub(crate) async fn account_trait(
    w: &World,
    updated: bool,
    ns: &str,
    account: &str,
    stripe: Option<&str>,
    billing: Option<&str>,
) {
    let account = facts(ns, account, stripe, billing);
    let key = format!("account-{}-{}", account.namespace, account.account_id);
    if updated {
        emit(
            w,
            "product.account.updated",
            "product",
            &key,
            Uuid::now_v7(),
            &AccountUpdatedV1 { account },
        )
        .await;
    } else {
        emit(
            w,
            "product.account.created",
            "product",
            &key,
            Uuid::now_v7(),
            &AccountCreatedV1 { account },
        )
        .await;
    }
}

/// `crm.company_account.linked|unlinked`: the subject is the company.
pub(crate) async fn company_account(
    w: &World,
    company: &CompanyInfo,
    account_ref: &str,
    linked: bool,
) {
    let key = format!("company-{}", company.key);
    if linked {
        emit(
            w,
            "crm.company_account.linked",
            "crm",
            &key,
            company.id,
            &CompanyAccountLinkedV1 {
                company: company.key.clone(),
                account_ref: account_ref.to_owned(),
                link_source: LinkSource::Auto,
            },
        )
        .await;
    } else {
        emit(
            w,
            "crm.company_account.unlinked",
            "crm",
            &key,
            company.id,
            &CompanyAccountUnlinkedV1 {
                company: company.key.clone(),
                account_ref: account_ref.to_owned(),
                link_source: LinkSource::Auto,
            },
        )
        .await;
    }
}

pub(crate) async fn domain_added(w: &World, company: &CompanyInfo, domain: &str) {
    emit(
        w,
        "crm.company.domain_added",
        "crm",
        &format!("company-{}", company.key),
        company.id,
        &CompanyDomainAddedV1 {
            domain: domain.to_owned(),
            primary: true,
        },
    )
    .await;
}

/// Delivers the pending events and runs the jobs they enqueued (and the ones those enqueued).
pub(crate) async fn settle(w: &World) {
    for _ in 0..4 {
        wrapt_testkit::events::drain(&w.events, w.test.db())
            .await
            .unwrap();
        w.run_jobs(false).await;
    }
}

/// The nightly run: every customer of every source.
pub(crate) async fn nightly(w: &World) {
    let cx = w.system_cx();
    let mut tx = wrapt_db::Tx::begin(&w.deps.db, wrapt_revenue::SCHEMA, &cx)
        .await
        .unwrap();
    wrapt_revenue::enqueue_map(&w.deps, &mut tx, &wrapt_revenue::MapArgs::default())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    settle(w).await;
}

/// The current link: account, account method, company key, company method.
pub(crate) async fn current(
    w: &World,
    source: &SourceRef,
    customer: &str,
) -> Option<(
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
)> {
    sqlx::query_as(
        "SELECT account_ref, account_method, company_key, company_method FROM revenue.customer_link
         WHERE source_id = $1 AND stripe_customer_id = $2 AND valid_to IS NULL",
    )
    .bind(source.id)
    .bind(customer)
    .fetch_optional(w.test.admin())
    .await
    .unwrap()
}

pub(crate) async fn rows(w: &World, source: &SourceRef, customer: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM revenue.customer_link WHERE source_id = $1 AND stripe_customer_id = $2",
    )
    .bind(source.id)
    .bind(customer)
    .fetch_one(w.test.admin())
    .await
    .unwrap()
}

pub(crate) async fn suggestions(
    w: &World,
    source: &SourceRef,
    customer: &str,
) -> Vec<(Option<String>, Option<String>, String, String)> {
    sqlx::query_as(
        "SELECT account_ref, company_key, reason, status FROM revenue.link_suggestion
         WHERE source_id = $1 AND stripe_customer_id = $2 ORDER BY reason, account_ref, company_key",
    )
    .bind(source.id)
    .bind(customer)
    .fetch_all(w.test.admin())
    .await
    .unwrap()
}

fn s(v: &str) -> Option<String> {
    Some(v.to_owned())
}

// ---- H1: the projections ----------------------------------------------------------------------

#[tokio::test]
async fn account_traits_follow_created_updated_and_cleared() {
    let Some((w, _)) = setup("map_h1a").await else {
        return;
    };
    let traits = || async {
        sqlx::query_as::<_, (String, String, Option<String>, Option<String>)>(
            "SELECT namespace, account_id, stripe_customer_id, billing_source FROM revenue.account_trait ORDER BY 1, 2",
        )
        .fetch_all(w.test.admin())
        .await
        .unwrap()
    };
    account_trait(&w, false, "quince", "ws_1", Some(CUS), Some("quince")).await;
    account_trait(&w, false, "quince", "ws_2", None, None).await;
    settle(&w).await;
    assert_eq!(
        traits().await,
        vec![
            ("quince".into(), "ws_1".into(), s(CUS), s("quince")),
            ("quince".into(), "ws_2".into(), None, None),
        ]
    );
    // The customer changes, then the trait is cleared (blank counts as none).
    account_trait(&w, true, "quince", "ws_1", Some(CUS2), Some("quince")).await;
    account_trait(&w, true, "quince", "ws_2", Some("  "), Some("")).await;
    settle(&w).await;
    assert_eq!(traits().await[0].2, s(CUS2));
    assert_eq!(traits().await[1].2, None);
    account_trait(&w, true, "quince", "ws_1", None, None).await;
    settle(&w).await;
    assert_eq!(traits().await[0].2, None);
}

#[tokio::test]
async fn account_company_follows_link_relink_and_unlink() {
    let Some((w, _)) = setup("map_h1b").await else {
        return;
    };
    let a = w.crm.add_company("C-1", "Acme Robotics");
    let b = w.crm.add_company("C-2", "Beta Labs");
    let read = || async {
        sqlx::query_as::<_, (String, String)>(
            "SELECT account_ref, company_key FROM revenue.account_company ORDER BY 1",
        )
        .fetch_all(w.test.admin())
        .await
        .unwrap()
    };
    company_account(&w, &a, "quince:ws_1", true).await;
    settle(&w).await;
    assert_eq!(read().await, vec![("quince:ws_1".into(), "C-1".into())]);
    // The account moves to another company; the first company's late unlink does not remove it.
    company_account(&w, &b, "quince:ws_1", true).await;
    company_account(&w, &a, "quince:ws_1", false).await;
    settle(&w).await;
    assert_eq!(read().await, vec![("quince:ws_1".into(), "C-2".into())]);
    company_account(&w, &b, "quince:ws_1", false).await;
    settle(&w).await;
    assert!(read().await.is_empty());
}

#[tokio::test]
async fn a_repeated_projection_event_changes_nothing() {
    let Some((w, _)) = setup("map_h1c").await else {
        return;
    };
    account_trait(&w, false, "quince", "ws_1", Some(CUS), Some("quince")).await;
    settle(&w).await;
    let before: Value = sqlx::query_scalar("SELECT to_jsonb(t) FROM revenue.account_trait t")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    w.clock.advance(jiff::SignedDuration::from_mins(5));
    account_trait(&w, true, "quince", "ws_1", Some(CUS), Some("quince")).await;
    settle(&w).await;
    let after: Value = sqlx::query_scalar("SELECT to_jsonb(t) FROM revenue.account_trait t")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(before, after);
}

// ---- H2: the account methods --------------------------------------------------------------------

#[tokio::test]
async fn a_product_trait_links_the_account_and_announces_it() {
    let Some((w, src)) = setup("map_h2a").await else {
        return;
    };
    customer(&w, &src, CUS, json!({})).await;
    state(&w, &src, CUS, 30_000).await;
    account_trait(&w, false, "quince", "ws_1", Some(CUS), Some("quince")).await;
    settle(&w).await;
    assert_eq!(
        current(&w, &src, CUS).await,
        Some((s("quince:ws_1"), s("product_trait"), None, None))
    );
    let mapped = w.events_of("revenue.customer.mapped").await;
    assert_eq!(mapped.len(), 1, "{mapped:?}");
    assert_eq!(mapped[0]["new_account_ref"], "quince:ws_1");
    assert_eq!(mapped[0]["account_method"], "product_trait");
    assert!(mapped[0]["old_account_ref"].is_null());
    // The dictionary push for the link ran.
    let pushed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM revenue.dict_pushed WHERE table_name = 'customer_links' AND NOT deleted",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(pushed, 1);
    // A trait for another billing source is not this source's.
    account_trait(&w, false, "toucan", "ws_9", Some(CUS2), Some("toucan")).await;
    customer(&w, &src, CUS2, json!({})).await;
    settle(&w).await;
    assert_eq!(current(&w, &src, CUS2).await, None);
}

#[tokio::test]
async fn stripe_metadata_and_checkout_references_link_the_account() {
    let Some((w, src)) = setup("map_h2b").await else {
        return;
    };
    // Customer metadata: a bare id gets the source key as its namespace.
    customer(&w, &src, CUS, json!({"metadata": {"workspace_id": "ws_7"}})).await;
    // A colon is taken as written.
    customer(
        &w,
        &src,
        CUS2,
        json!({"metadata": {"workspace_id": "toucan:ws_8"}}),
    )
    .await;
    // The subscription's metadata when the customer has none.
    let c3 = "cus_DT7cMap03";
    customer(&w, &src, c3, json!({})).await;
    put(
        &w,
        &src,
        Table::Subscriptions,
        &json!({"id": "sub_DT7cMap03", "customer": c3, "status": "active",
        "created": 1_790_000_000, "metadata": {"workspace_id": "ws_9"}}),
    )
    .await;
    // A completed checkout session's client reference.
    let c4 = "cus_DT7cMap04";
    customer(&w, &src, c4, json!({})).await;
    put(
        &w,
        &src,
        Table::CheckoutSessions,
        &json!({"id": "cs_DT7cMap04", "customer": c4, "status": "complete",
        "mode": "subscription", "client_reference_id": "quince:ws_10", "created": 1_790_000_000}),
    )
    .await;
    // An open session is no reference.
    let c5 = "cus_DT7cMap05";
    customer(&w, &src, c5, json!({})).await;
    put(
        &w,
        &src,
        Table::CheckoutSessions,
        &json!({"id": "cs_DT7cMap05", "customer": c5, "status": "open",
        "mode": "subscription", "client_reference_id": "quince:ws_11", "created": 1_790_000_000}),
    )
    .await;
    nightly(&w).await;
    assert_eq!(
        current(&w, &src, CUS).await,
        Some((s("quince:ws_7"), s("stripe_metadata"), None, None))
    );
    assert_eq!(
        current(&w, &src, CUS2).await,
        Some((s("toucan:ws_8"), s("stripe_metadata"), None, None))
    );
    assert_eq!(
        current(&w, &src, c3).await,
        Some((s("quince:ws_9"), s("stripe_metadata"), None, None))
    );
    assert_eq!(
        current(&w, &src, c4).await,
        Some((s("quince:ws_10"), s("checkout_reference"), None, None))
    );
    assert_eq!(current(&w, &src, c5).await, None);
}

#[tokio::test]
async fn the_strongest_method_wins_and_a_disagreement_opens_a_queue_item() {
    let Some((w, src)) = setup("map_h2c").await else {
        return;
    };
    customer(
        &w,
        &src,
        CUS,
        json!({"metadata": {"workspace_id": "ws_meta"}}),
    )
    .await;
    put(
        &w,
        &src,
        Table::CheckoutSessions,
        &json!({"id": "cs_DT7cPrec", "customer": CUS, "status": "complete",
        "mode": "subscription", "client_reference_id": "quince:ws_check", "created": 1_790_000_000}),
    )
    .await;
    nightly(&w).await;
    // metadata beats checkout_reference; the checkout reference is a question for a person.
    assert_eq!(
        current(&w, &src, CUS).await.unwrap().1,
        s("stripe_metadata")
    );
    assert_eq!(current(&w, &src, CUS).await.unwrap().0, s("quince:ws_meta"));
    let open = suggestions(&w, &src, CUS).await;
    assert_eq!(open.len(), 1, "{open:?}");
    assert_eq!(open[0].0, s("quince:ws_check"));
    assert_eq!(open[0].3, "open");
    assert!(
        open[0].2.starts_with("conflict: checkout_reference"),
        "{open:?}"
    );
    // The product trait is stronger still: it replaces the metadata link (a higher method).
    account_trait(&w, false, "quince", "ws_trait", Some(CUS), Some("quince")).await;
    settle(&w).await;
    assert_eq!(
        current(&w, &src, CUS).await.unwrap().0,
        s("quince:ws_trait")
    );
    assert_eq!(current(&w, &src, CUS).await.unwrap().1, s("product_trait"));
    // When the trait goes away the next method takes over again.
    account_trait(&w, true, "quince", "ws_trait", None, None).await;
    settle(&w).await;
    assert_eq!(current(&w, &src, CUS).await.unwrap().0, s("quince:ws_meta"));
    // Two history rows closed on the way: metadata, trait, metadata again.
    assert_eq!(rows(&w, &src, CUS).await, 3);
}

#[tokio::test]
async fn a_lower_method_never_overwrites_a_manual_link() {
    let Some((w, src)) = setup("map_h2d").await else {
        return;
    };
    use wrapt_revenue_api::{LinkCustomer, RevenueMapping};
    customer(
        &w,
        &src,
        CUS,
        json!({"metadata": {"workspace_id": "ws_meta"}}),
    )
    .await;
    let svc = wrapt_revenue::service(w.deps.clone());
    let maya = w.cx(crate::support::admin(&[
        wrapt_core::principal::DataClass::Revenue,
    ]));
    svc.link_customer(
        &maya,
        "quince",
        CUS,
        LinkCustomer {
            account_ref: s("quince:ws_manual"),
            company_key: None,
        },
    )
    .await
    .unwrap();
    account_trait(&w, false, "quince", "ws_trait", Some(CUS), Some("quince")).await;
    nightly(&w).await;
    let cur = current(&w, &src, CUS).await.unwrap();
    assert_eq!((cur.0, cur.1), (s("quince:ws_manual"), s("manual")));
}

#[tokio::test]
async fn a_customer_moving_accounts_closes_the_old_validity_row() {
    let Some((w, src)) = setup("map_h2e").await else {
        return;
    };
    customer(&w, &src, CUS, json!({})).await;
    state(&w, &src, CUS, 10_000).await;
    account_trait(&w, false, "quince", "ws_1", Some(CUS), Some("quince")).await;
    settle(&w).await;
    account_trait(&w, true, "quince", "ws_1", None, None).await;
    account_trait(&w, false, "quince", "ws_2", Some(CUS), Some("quince")).await;
    settle(&w).await;
    assert_eq!(current(&w, &src, CUS).await.unwrap().0, s("quince:ws_2"));
    let history: Vec<(Option<String>, bool)> = sqlx::query_as(
        "SELECT account_ref, valid_to IS NOT NULL FROM revenue.customer_link
         WHERE source_id = $1 AND stripe_customer_id = $2 ORDER BY valid_from, id",
    )
    .bind(src.id)
    .bind(CUS)
    .fetch_all(w.test.admin())
    .await
    .unwrap();
    assert_eq!(
        history,
        vec![(s("quince:ws_1"), true), (s("quince:ws_2"), false)]
    );
    // The events carry the old and the new account with a rising revision.
    let mapped = w.events_of("revenue.customer.mapped").await;
    let last = mapped.last().unwrap();
    assert_eq!(last["old_account_ref"], "quince:ws_1");
    assert_eq!(last["new_account_ref"], "quince:ws_2");
    let first = mapped.first().unwrap()["revision_at"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        last["revision_at"].as_str().unwrap() > first.as_str(),
        "{mapped:?}"
    );
}

#[tokio::test]
async fn several_stripe_customers_may_share_an_account() {
    let Some((w, src)) = setup("map_h2f").await else {
        return;
    };
    let acme = w.crm.add_company("C-1", "Acme Robotics");
    customer(&w, &src, CUS, json!({"metadata": {"workspace_id": "ws_1"}})).await;
    customer(
        &w,
        &src,
        CUS2,
        json!({"metadata": {"workspace_id": "ws_1"}, "email": "ap@acme.example"}),
    )
    .await;
    nightly(&w).await;
    assert_eq!(current(&w, &src, CUS).await.unwrap().0, s("quince:ws_1"));
    assert_eq!(current(&w, &src, CUS2).await.unwrap().0, s("quince:ws_1"));
    // The account's company reaches both.
    company_account(&w, &acme, "quince:ws_1", true).await;
    settle(&w).await;
    assert_eq!(current(&w, &src, CUS).await.unwrap().2, s("C-1"));
    assert_eq!(current(&w, &src, CUS2).await.unwrap().2, s("C-1"));
    assert_eq!(
        current(&w, &src, CUS).await.unwrap().3,
        s("account_company")
    );
}

// ---- H2: the company methods --------------------------------------------------------------------

#[tokio::test]
async fn the_resolver_links_a_company_by_business_domain_only() {
    let Some((w, src)) = setup("map_h2g").await else {
        return;
    };
    let acme = w.crm.add_company("C-1", "Acme Robotics");
    w.crm
        .set_domain("acme.example", Some("C-1"), MatchRule::DomainExact);
    w.crm.set_domain("mail.example", None, MatchRule::FreeMail);
    w.crm
        .set_domain("unknown.example", None, MatchRule::UnknownBusinessDomain);
    w.crm
        .set_domain("tmp.example", Some("C-1"), MatchRule::Created);
    // Billing email on a business domain: DomainExact applies.
    customer(
        &w,
        &src,
        CUS,
        json!({"email": "ap@acme.example", "name": "Acme"}),
    )
    .await;
    // Free mail never links; an unknown domain does not create a company.
    customer(
        &w,
        &src,
        CUS2,
        json!({"email": "someone@mail.example", "name": "Someone"}),
    )
    .await;
    let c3 = "cus_DT7cMap03";
    customer(
        &w,
        &src,
        c3,
        json!({"email": "x@unknown.example", "name": "Unknown Ltd"}),
    )
    .await;
    // `Created` is not a link rule either.
    let c4 = "cus_DT7cMap04";
    customer(
        &w,
        &src,
        c4,
        json!({"email": "y@tmp.example", "name": "Tmp"}),
    )
    .await;
    nightly(&w).await;
    assert_eq!(
        current(&w, &src, CUS).await,
        Some((None, None, s("C-1"), s("crm_resolver_domain")))
    );
    assert_eq!(current(&w, &src, CUS2).await, None);
    assert_eq!(current(&w, &src, c3).await, None);
    assert_eq!(current(&w, &src, c4).await, None);
    let _ = acme;
    // Only reads: the fake CRM has the same single company.
    let unique: std::collections::BTreeSet<_> = w.crm.resolved().into_iter().collect();
    assert!(unique.contains("acme.example") && unique.contains("mail.example"));
}

#[tokio::test]
async fn hints_are_tried_in_order_metadata_domain_website_then_billing_email() {
    let Some((w, src)) = setup("map_h2h").await else {
        return;
    };
    w.crm.add_company("C-1", "Acme Robotics");
    w.crm.add_company("C-2", "Beta Labs");
    w.crm
        .set_domain("beta.example", Some("C-2"), MatchRule::DomainExact);
    w.crm
        .set_domain("acme.example", Some("C-1"), MatchRule::DomainExact);
    customer(
        &w,
        &src,
        CUS,
        json!({"email": "ap@acme.example",
               "metadata": {"domain": "beta.example", "website": "https://www.gamma.example/x"}}),
    )
    .await;
    nightly(&w).await;
    // The metadata domain answers first and wins; later hints are not needed.
    assert_eq!(current(&w, &src, CUS).await.unwrap().2, s("C-2"));
    assert_eq!(
        w.crm.resolved().first().map(String::as_str),
        Some("beta.example")
    );
}

#[tokio::test]
async fn the_accounts_company_beats_the_resolver_and_a_disagreement_is_queued() {
    let Some((w, src)) = setup("map_h2i").await else {
        return;
    };
    let acme = w.crm.add_company("C-1", "Acme Robotics");
    w.crm.add_company("C-2", "Beta Labs");
    w.crm
        .set_domain("beta.example", Some("C-2"), MatchRule::DomainExact);
    customer(
        &w,
        &src,
        CUS,
        json!({"email": "ap@beta.example", "metadata": {"workspace_id": "ws_1"}}),
    )
    .await;
    company_account(&w, &acme, "quince:ws_1", true).await;
    nightly(&w).await;
    let cur = current(&w, &src, CUS).await.unwrap();
    assert_eq!((cur.2, cur.3), (s("C-1"), s("account_company")));
    let open = suggestions(&w, &src, CUS).await;
    assert_eq!(open.len(), 1, "{open:?}");
    assert_eq!(open[0].1, s("C-2"));
    assert!(open[0].2.starts_with("conflict:"), "{open:?}");
    // The CRM unlinks the account: the resolver's company takes over, and its candidate is closed.
    company_account(&w, &acme, "quince:ws_1", false).await;
    settle(&w).await;
    let cur = current(&w, &src, CUS).await.unwrap();
    assert_eq!((cur.2, cur.3), (s("C-2"), s("crm_resolver_domain")));
    assert_eq!(suggestions(&w, &src, CUS).await[0].3, "accepted");
}

#[tokio::test]
async fn a_new_domain_in_the_crm_links_customers_without_waiting_for_the_night() {
    let Some((w, src)) = setup("map_h2j").await else {
        return;
    };
    let acme = w.crm.add_company("C-1", "Acme Robotics");
    customer(&w, &src, CUS, json!({"email": "ap@acme.example"})).await;
    nightly(&w).await;
    assert_eq!(current(&w, &src, CUS).await, None);
    w.crm
        .set_domain("acme.example", Some("C-1"), MatchRule::DomainExact);
    domain_added(&w, &acme, "acme.example").await;
    settle(&w).await;
    assert_eq!(current(&w, &src, CUS).await.unwrap().2, s("C-1"));
}

// ---- H2: bookkeeping ----------------------------------------------------------------------------

#[tokio::test]
async fn a_second_run_changes_nothing() {
    let Some((w, src)) = setup("map_h2k").await else {
        return;
    };
    let acme = w.crm.add_company("C-1", "Acme Robotics");
    w.crm
        .set_domain("acme.example", Some("C-1"), MatchRule::DomainExact);
    customer(
        &w,
        &src,
        CUS,
        json!({"email": "ap@acme.example", "metadata": {"workspace_id": "ws_1"}}),
    )
    .await;
    state(&w, &src, CUS, 5_000).await;
    nightly(&w).await;
    let events = w.events_of("revenue.customer.mapped").await.len();
    let revision: Value =
        sqlx::query_scalar("SELECT to_jsonb(revision_at) FROM revenue.customer_state")
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    nightly(&w).await;
    nightly(&w).await;
    assert_eq!(w.events_of("revenue.customer.mapped").await.len(), events);
    assert_eq!(rows(&w, &src, CUS).await, 1);
    let again: Value =
        sqlx::query_scalar("SELECT to_jsonb(revision_at) FROM revenue.customer_state")
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert_eq!(revision, again);
    let _ = acme;
}

#[tokio::test]
async fn tombstoned_customers_are_skipped() {
    let Some((w, src)) = setup("map_h2l").await else {
        return;
    };
    customer(&w, &src, CUS, json!({"metadata": {"workspace_id": "ws_1"}})).await;
    sqlx::query(
        "INSERT INTO revenue.privacy_tombstone (source_id, stripe_customer_id, erased_at, salt)
         VALUES ($1, $2, now(), '\\x00'::bytea)",
    )
    .bind(src.id)
    .bind(CUS)
    .execute(w.test.admin())
    .await
    .unwrap();
    nightly(&w).await;
    assert_eq!(current(&w, &src, CUS).await, None);
    assert!(w.events_of("revenue.customer.mapped").await.is_empty());
}

#[tokio::test]
async fn an_erasure_committed_during_the_lookups_leaves_no_link_and_no_event() {
    let Some((w, src)) = setup("map_m1").await else {
        return;
    };
    w.crm.add_company("C-1", "Acme Robotics");
    customer(&w, &src, CUS, json!({"metadata": {"workspace_id": "ws_1"}})).await;
    // The erasure commits after the job checked the tombstone and before it writes: the name
    // search is the last lookup.
    let pool = w.test.admin().clone();
    let (source_id, customer_id) = (src.id, CUS.to_owned());
    w.crm.on_search(std::sync::Arc::new(move || {
        let (pool, customer_id) = (pool.clone(), customer_id.clone());
        Box::pin(async move {
            sqlx::query(
                "INSERT INTO revenue.privacy_tombstone (source_id, stripe_customer_id, erased_at, salt)
                 VALUES ($1, $2, now(), '\\x00'::bytea) ON CONFLICT DO NOTHING",
            )
            .bind(source_id)
            .bind(customer_id)
            .execute(&pool)
            .await
            .unwrap();
        })
    }));
    nightly(&w).await;
    assert_eq!(current(&w, &src, CUS).await, None, "no link after erasure");
    assert!(w.events_of("revenue.customer.mapped").await.is_empty());
}

#[tokio::test]
async fn a_failing_crm_retries_and_the_gate_holds_the_job() {
    let Some((w, src)) = setup("map_h2m").await else {
        return;
    };
    w.crm.add_company("C-1", "Acme Robotics");
    w.crm
        .set_domain("acme.example", Some("C-1"), MatchRule::DomainExact);
    customer(&w, &src, CUS, json!({"email": "ap@acme.example"})).await;
    w.crm.go_down(true);
    nightly(&w).await;
    assert_eq!(current(&w, &src, CUS).await, None);
    w.crm.go_down(false);
    w.run_jobs(true).await;
    assert_eq!(current(&w, &src, CUS).await.unwrap().2, s("C-1"));
}

#[test]
fn companies_are_plain_data() {
    let c = CompanyInfo {
        id: Uuid::nil(),
        key: "C-1".into(),
        name: "Acme".into(),
    };
    assert_eq!(c.clone(), c);
}
