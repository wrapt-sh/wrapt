//! What Revenue adds to organizations (ADR-0126 section 7): the Stripe customers that belong to
//! one, asserted from the current links, and the Billing section of the record. Needs
//! `WRAPT_TEST_DATABASE_URL`.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_plugins_api::PluginState;
use wrapt_revenue_api::{LinkCustomer, RevenueMapping};

use crate::merge::{W, force_state};
use crate::merge_plugins::{SOURCE, key_of, linked_customer, revenue_world, run_jobs};
use crate::peek::peek_for;

const CUSTOMER: &str = "revenue.stripe_customer";
const BILLING: &str = "revenue.billing";

/// Runs the back-fill as its schedule does.
pub(crate) async fn back_fill(w: &W) {
    let p = &w.t.app.platform;
    let mut tx = wrapt_db::Tx::begin(w.t.test.db(), wrapt_revenue::SCHEMA, &w.cx)
        .await
        .unwrap();
    p.late_jobs
        .get()
        .unwrap()
        .enqueue(
            &mut tx,
            wrapt_jobs::JobDraft::new("revenue.directory_identifiers", &json!({})),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    run_jobs(w).await;
}

/// The current Stripe customers of the Directory: `(value, record, method, data class)`.
async fn held(w: &W) -> Vec<(String, Uuid, String, Option<String>)> {
    sqlx::query_as(
        "SELECT i.value_norm, i.entity_id, a.method, a.data_class FROM directory.identifier i \
         JOIN directory.identifier_assertion a ON a.identifier_id = i.id AND a.valid_to IS NULL \
         WHERE i.kind = $1 AND a.source_plugin = 'revenue' AND i.valid_to IS NULL ORDER BY 1",
    )
    .bind(CUSTOMER)
    .fetch_all(w.t.test.admin())
    .await
    .unwrap()
}

fn at(value: &str, record: Uuid, method: &str) -> (String, Uuid, String, Option<String>) {
    (
        value.to_owned(),
        record,
        method.to_owned(),
        Some("revenue".to_owned()),
    )
}

async fn link(w: &W, customer: &str, company: Uuid) {
    let input = LinkCustomer {
        account_ref: None,
        company_key: Some(key_of(w, company).await),
    };
    wrapt_app::revenue_service(&w.t.app.platform)
        .link_customer(&w.admin, "quince", customer, input)
        .await
        .unwrap();
}

/// The links made before Revenue told the Directory about them are asserted by the back-fill, a
/// closed link and a customer without a company are not; after that every change of a link moves
/// the identifier in the same transaction.
#[tokio::test]
async fn stripe_identifier_asserted_for_current_links() {
    let (w, a, b) = revenue_world().await;
    linked_customer(&w, "cus_one", a).await;
    linked_customer(&w, "cus_two", b).await;
    linked_customer(&w, "cus_gone", a).await;
    sqlx::query(
        "UPDATE revenue.customer_link SET valid_to = now() WHERE stripe_customer_id = 'cus_gone'",
    )
    .execute(w.t.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO revenue.customer_link (id, source_id, stripe_customer_id, account_ref, \
           account_method) VALUES ($1, $2, 'cus_account', 'quince:ws_1', 'manual')",
    )
    .bind(Uuid::now_v7())
    .bind(SOURCE)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    back_fill(&w).await;
    let first = [
        at("quince:cus_one", a, "manual"),
        at("quince:cus_two", b, "manual"),
    ];
    assert_eq!(held(&w).await, first);
    let sources: Vec<String> =
        sqlx::query_scalar("SELECT unnest(sources) FROM directory.organization WHERE id = $1")
            .bind(a)
            .fetch_all(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(sources, ["crm", "revenue"]);

    // Again: nothing changes, nothing is announced.
    let asserted = w.events("directory.identifier.asserted").await;
    back_fill(&w).await;
    assert_eq!(held(&w).await, first);
    assert_eq!(w.events("directory.identifier.asserted").await, asserted);

    // Live: a person links the customer to another company, and one without a company.
    link(&w, "cus_one", b).await;
    link(&w, "cus_account", a).await;
    let moved = [
        at("quince:cus_account", a, "manual"),
        at("quince:cus_one", b, "manual"),
        at("quince:cus_two", b, "manual"),
    ];
    assert_eq!(held(&w).await, moved);
    // And takes the link away.
    wrapt_app::revenue_service(&w.t.app.platform)
        .unlink_customer(&w.admin, "quince", "cus_one")
        .await
        .unwrap();
    assert_eq!(held(&w).await, [moved[0].clone(), moved[2].clone()]);
}

/// The Directory moves the identifier with the organization, Revenue then moves its link: they
/// agree after a merge and after its undo.
#[tokio::test]
async fn a_merge_and_its_undo_keep_identifier_and_link_together() {
    let (w, loser, survivor) = revenue_world().await;
    linked_customer(&w, "cus_one", loser).await;
    linked_customer(&w, "cus_two", survivor).await;
    back_fill(&w).await;
    let before = held(&w).await;
    let record = w
        .merges()
        .merge_organization(&w.admin, loser, survivor)
        .await
        .unwrap()
        .merge_record;
    let both = [
        at("quince:cus_one", survivor, "manual"),
        at("quince:cus_two", survivor, "manual"),
    ];
    assert_eq!(held(&w).await, both, "at once, with the merge");
    w.drain().await;
    run_jobs(&w).await;
    assert_eq!(held(&w).await, both, "after Revenue followed");
    w.merges().unmerge(&w.admin, record).await.unwrap();
    assert_eq!(held(&w).await, before);
    w.drain().await;
    run_jobs(&w).await;
    assert_eq!(held(&w).await, before);
}

/// Somebody confirms a link after the merge. That is a later change, so the undo leaves the
/// customer where it is, in Revenue and in the Directory, and the record that comes back is not
/// said to be known to Revenue.
#[tokio::test]
async fn an_undo_keeps_a_link_that_was_edited_after_the_merge() {
    let (w, loser, survivor) = revenue_world().await;
    linked_customer(&w, "cus_one", loser).await;
    // Revenue found the company by its domain.
    sqlx::query(
        "UPDATE revenue.customer_link SET company_method = 'crm_resolver_domain', \
           company_confidence = 0.9",
    )
    .execute(w.t.test.admin())
    .await
    .unwrap();
    back_fill(&w).await;
    assert_eq!(
        held(&w).await,
        [at("quince:cus_one", loser, "domain_exact")]
    );
    let record = w
        .merges()
        .merge_organization(&w.admin, loser, survivor)
        .await
        .unwrap()
        .merge_record;
    w.drain().await;
    run_jobs(&w).await;
    assert_eq!(
        held(&w).await,
        [at("quince:cus_one", survivor, "domain_exact")]
    );
    link(&w, "cus_one", survivor).await;
    let edited = [at("quince:cus_one", survivor, "manual")];
    assert_eq!(held(&w).await, edited);

    let undone = w.merges().unmerge(&w.admin, record).await.unwrap();
    assert_eq!(held(&w).await, edited, "the undo leaves the later change");
    assert!(
        (undone.kept.iter()).any(|k| k.table == "identifier" && k.reason == "changed_after_merge"),
        "{:?}",
        undone.kept
    );
    w.drain().await;
    run_jobs(&w).await;
    back_fill(&w).await;
    assert_eq!(held(&w).await, edited);
    let linked: Vec<Uuid> =
        sqlx::query_scalar("SELECT company_id FROM revenue.customer_link WHERE valid_to IS NULL")
            .fetch_all(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(linked, [survivor], "Revenue says the same");
    for (record, want) in [(loser, vec!["crm"]), (survivor, vec!["crm", "revenue"])] {
        let sources: Vec<String> =
            sqlx::query_scalar("SELECT unnest(sources) FROM directory.organization WHERE id = $1")
                .bind(record)
                .fetch_all(w.t.test.admin())
                .await
                .unwrap();
        assert_eq!(sources, want);
    }
}

/// The Directory refuses one value of the batch: the others are written one by one, each with its
/// event, as if the batch had never been tried.
#[tokio::test]
async fn a_batch_with_a_refused_customer_announces_the_others() {
    let (w, a, b) = revenue_world().await;
    linked_customer(&w, "cus_one", a).await;
    linked_customer(&w, "cus_two", b).await;
    linked_customer(&w, &format!("cus_{}", "x".repeat(500)), a).await;
    let before = w.events("directory.identifier.asserted").await;
    back_fill(&w).await;
    assert_eq!(
        held(&w).await,
        [
            at("quince:cus_one", a, "manual"),
            at("quince:cus_two", b, "manual"),
        ]
    );
    let announced = w.events("directory.identifier.asserted").await - before;
    assert_eq!(announced, 2, "one event for each identifier");
}

/// Billing data of one record is the same read alone and in a batch, and the batch is one read.
#[tokio::test]
async fn billing_of_many_equals_billing_of_one() {
    let (w, a, b) = revenue_world().await;
    let (_, bare) = w.company("Bare Example", "bare.example").await;
    linked_customer(&w, "cus_one", a).await;
    linked_customer(&w, "cus_two", a).await;
    linked_customer(&w, "cus_three", b).await;
    // The second customer of the first company pays in another currency, the third left.
    sqlx::query(
        "UPDATE revenue.customer_state SET plan = v.plan, status = v.status, \
           mrr_cents = v.mrr, currency = v.currency, paying_since = v.since::timestamptz \
         FROM (VALUES ('cus_one', 'Team', 'paying', 12000, 'usd', '2026-03-01T00:00:00Z'), \
                      ('cus_two', 'Solo', 'past_due', 900, 'eur', '2025-11-20T00:00:00Z'), \
                      ('cus_three', 'Team', 'churned', 0, 'usd', NULL)) \
           AS v(customer, plan, status, mrr, currency, since) \
         WHERE stripe_customer_id = v.customer",
    )
    .execute(w.t.test.admin())
    .await
    .unwrap();
    let provider = wrapt_app::modules::revenue::billing_section(&w.t.app.platform);
    assert_eq!(provider.plugin(), "revenue");
    let many = provider
        .facets_for_many(&w.admin, BILLING, &[a, b, bare])
        .await
        .unwrap();
    for id in [a, b, bare] {
        let one = provider
            .facets_for_many(&w.admin, BILLING, &[id])
            .await
            .unwrap();
        assert_eq!(one.get(&id), many.get(&id));
    }
    assert!(!many.contains_key(&bare), "a record without a customer");
    assert_eq!(
        serde_json::to_value(&many[&a]).unwrap(),
        json!([
            {"id": "customers", "label": "Stripe customers", "value": {"type": "number", "value": 2}},
            {"id": "mrr_eur", "label": "MRR",
             "value": {"type": "money", "value": {"minor": 900, "currency": "eur"}}},
            {"id": "mrr_usd", "label": "MRR",
             "value": {"type": "money", "value": {"minor": 12000, "currency": "usd"}}},
            {"id": "plan", "label": "Plan", "value": {"type": "text", "value": "Solo, Team"}},
            {"id": "status", "label": "Status",
             "value": {"type": "text", "value": "Past due, Paying"}},
            {"id": "paying_since", "label": "Paying since",
             "value": {"type": "date", "value": "2025-11-20"}},
        ])
    );
    assert_eq!(
        serde_json::to_value(&many[&b]).unwrap(),
        json!([
            {"id": "customers", "label": "Stripe customers", "value": {"type": "number", "value": 1}},
            {"id": "mrr_usd", "label": "MRR",
             "value": {"type": "money", "value": {"minor": 0, "currency": "usd"}}},
            {"id": "plan", "label": "Plan", "value": {"type": "text", "value": "Team"}},
            {"id": "status", "label": "Status", "value": {"type": "text", "value": "Churned"}},
        ])
    );
}

/// The record shows the section and the identifier to readers of revenue data only, and the
/// section not at all while Revenue is off.
#[tokio::test]
async fn the_record_shows_billing_to_revenue_readers_while_revenue_is_on() {
    let (w, a, _) = revenue_world().await;
    linked_customer(&w, "cus_one", a).await;
    back_fill(&w).await;
    let key = key_of(&w, a).await;
    let peek = peek_for(w).await;
    let reader = peek
        .token(
            crate::support::MAYA,
            wrapt_core::principal::Role::Admin,
            &["crm:read", "revenue:read", "dc:revenue"],
        )
        .await;
    let other = peek.member(&["crm.pii"]).await;
    let stripe = |record: &Value| -> Value {
        record["identifiers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["kind"] == CUSTOMER)
            .cloned()
            .unwrap_or_default()
    };

    let seen = peek.ok(&reader, &key).await;
    assert_eq!(seen["sections"].as_array().unwrap().len(), 1, "{seen}");
    let section = &seen["sections"][0];
    assert_eq!(section["id"], BILLING);
    assert_eq!(section["name"], "Revenue Analytics");
    assert_eq!(section["title"], "Billing");
    assert_eq!(section["available"], true);
    assert_eq!(
        section["fields"][1],
        json!({"id": "mrr_usd", "label": "MRR",
               "value": {"type": "money", "minor": 12000, "currency": "usd"}})
    );
    assert_eq!(stripe(&seen)["value"], "quince:cus_one", "{seen}");
    assert_eq!(stripe(&seen)["label"], "Stripe customer");

    let seen = peek.ok(&other, &key).await;
    assert_eq!(seen["sections"], json!([]));
    assert_eq!(stripe(&seen)["value"], Value::Null, "{seen}");
    assert_eq!(stripe(&seen)["hidden"]["needs"], json!(["revenue"]));

    force_state(&peek.w.t, "revenue", PluginState::Disabled).await;
    let seen = peek.ok(&reader, &key).await;
    assert_eq!(seen["sections"], json!([]), "Revenue is off");
}
