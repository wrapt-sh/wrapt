//! The `revenue.crm_merged` consumer (plan DT7c D16 "CRM merges", task H4; ADR-0126 section 8,
//! DR5b): a `directory.organization.merged` event re-points links, account-company rows and open
//! candidates to the survivor, which the consumer resolves through the graph (chained merges),
//! and logs each moved row in `revenue.merge_move`. The CRM-era inputs changed in two ways only:
//! the event type and the flat payload (`from_id`, `from_ref`, `into_id`, `into_ref`,
//! `merge_record_id`, `source_plugin`); every expectation about the rows is the same. Needs
//! `WRAPT_TEST_CLICKHOUSE_*`.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_crm_api::CompanyMergedV1;
use wrapt_db::{Schema, Tx};
use wrapt_directory_api::EntityMergedV1;
use wrapt_graph::{Acl, NewEntity};
use wrapt_revenue::CompanyInfo;
use wrapt_revenue::raw::SourceRef;
use wrapt_revenue_api::{LinkCustomer, RevenueMapping};

use crate::mapping::{
    CUS, CUS2, company_account, current, customer, emit, rows, settle, setup, state, suggestions,
};
use crate::support::{World, admin};

const CRM: Schema = Schema::new("crm");

/// A company in the graph (the CRM registers its companies there) and in the fake CRM.
async fn company(w: &World, title: &str) -> CompanyInfo {
    let cx = w.system_cx();
    let mut tx = Tx::begin(&w.deps.db, CRM, &cx).await.unwrap();
    let id = Uuid::now_v7();
    let key = w
        .graph
        .register_entity(
            &mut tx,
            NewEntity {
                id,
                prefix: wrapt_crm_api::COMPANY,
                title: title.to_owned(),
                chip_state: None,
                acl: Acl::org(),
            },
        )
        .await
        .unwrap()
        .to_string();
    tx.commit().await.unwrap();
    let info = CompanyInfo {
        id,
        key,
        name: title.to_owned(),
    };
    w.crm.add(info.clone());
    info
}

async fn graph_merge(w: &World, loser: &CompanyInfo, winner: &CompanyInfo) {
    let cx = w.system_cx();
    let mut tx = Tx::begin(&w.deps.db, CRM, &cx).await.unwrap();
    w.graph.merge(&mut tx, loser.id, winner.id).await.unwrap();
    tx.commit().await.unwrap();
}

fn payload(from: &CompanyInfo, into: &CompanyInfo) -> EntityMergedV1 {
    EntityMergedV1 {
        from_id: from.id,
        from_ref: from.key.clone(),
        into_id: into.id,
        into_ref: into.key.clone(),
        merge_record_id: Uuid::now_v7(),
        source_plugin: "crm".to_owned(),
    }
}

async fn merged_event(w: &World, from: &CompanyInfo, into: &CompanyInfo) -> EntityMergedV1 {
    let p = payload(from, into);
    emit(
        w,
        "directory.organization.merged",
        "directory",
        &format!("company-{}", into.key),
        into.id,
        &p,
    )
    .await;
    p
}

async fn log_count(w: &World) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM revenue.merge_move")
        .fetch_one(w.test.admin())
        .await
        .unwrap()
}

/// Links a customer to `company` by hand.
async fn link(w: &World, src: &SourceRef, customer_id: &str, company: &CompanyInfo) {
    customer(w, src, customer_id, json!({})).await;
    state(w, src, customer_id, 12_000).await;
    wrapt_revenue::service(w.deps.clone())
        .link_customer(
            &w.cx(admin(&[wrapt_core::principal::DataClass::Revenue])),
            &src.key,
            customer_id,
            LinkCustomer {
                account_ref: None,
                company_key: Some(company.key.clone()),
            },
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn a_merge_re_points_links_account_companies_and_candidates() {
    let Some((w, src)) = setup("map_h4a").await else {
        return;
    };
    let loser = company(&w, "Kestrel Robotics Ltd").await;
    let survivor = company(&w, "Kestrel Robotics").await;
    let other = company(&w, "Beta Labs").await;
    // A manual link, an account-company link (with the account of a second customer) and one on
    // another company that the merge must not touch.
    link(&w, &src, CUS, &loser).await;
    link(&w, &src, "cus_DT7cOther", &other).await;
    customer(
        &w,
        &src,
        CUS2,
        json!({"metadata": {"workspace_id": "ws_2"}}),
    )
    .await;
    state(&w, &src, CUS2, 8_000).await;
    company_account(&w, &loser, "quince:ws_2", true).await;
    crate::mapping::nightly(&w).await;
    assert_eq!(
        current(&w, &src, CUS2).await.unwrap().2.as_deref(),
        Some(loser.key.as_str())
    );
    // An open candidate naming the loser.
    sqlx::query(
        "INSERT INTO revenue.link_suggestion (id, source_id, stripe_customer_id, company_id, company_key, company_name, reason, score)
         VALUES ($1, $2, 'cus_DT7cNameOnly', $3, $4, $5, 'name_match', 0.5)",
    )
    .bind(Uuid::now_v7())
    .bind(src.id)
    .bind(loser.id)
    .bind(&loser.key)
    .bind(&loser.name)
    .execute(w.test.admin())
    .await
    .unwrap();
    let before_events = w.events_of("revenue.customer.mapped").await.len();
    let revision_before: Value = sqlx::query_scalar(
        "SELECT to_jsonb(revision_at) FROM revenue.customer_state WHERE stripe_customer_id = $1",
    )
    .bind(CUS)
    .fetch_one(w.test.admin())
    .await
    .unwrap();

    graph_merge(&w, &loser, &survivor).await;
    let p = merged_event(&w, &loser, &survivor).await;
    settle(&w).await;

    // Both customers of the loser follow; the method stays, the history keeps the old row.
    for cus in [CUS, CUS2] {
        let cur = current(&w, &src, cus).await.unwrap();
        assert_eq!(cur.2.as_deref(), Some(survivor.key.as_str()), "{cus}");
        assert!(rows(&w, &src, cus).await >= 2, "{cus}");
    }
    assert_eq!(
        current(&w, &src, CUS).await.unwrap().3.as_deref(),
        Some("manual")
    );
    assert_eq!(
        current(&w, &src, CUS2).await.unwrap().3.as_deref(),
        Some("account_company")
    );
    let (via, evidence, company_id): (String, Value, Uuid) = sqlx::query_as(
        "SELECT created_via, evidence, company_id FROM revenue.customer_link
         WHERE stripe_customer_id = $1 AND valid_to IS NULL",
    )
    .bind(CUS)
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(via, "crm_merge");
    assert_eq!(evidence["merge_record"], json!(p.merge_record_id));
    assert_eq!(company_id, survivor.id);
    let closed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM revenue.customer_link WHERE stripe_customer_id = $1 AND valid_to IS NOT NULL AND company_id = $2",
    )
    .bind(CUS)
    .bind(loser.id)
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(closed, 1);
    // The projection and the candidate moved.
    let ac: Vec<(String, Uuid)> =
        sqlx::query_as("SELECT company_key, company_id FROM revenue.account_company")
            .fetch_all(w.test.admin())
            .await
            .unwrap();
    assert_eq!(ac, vec![(survivor.key.clone(), survivor.id)]);
    let cand = suggestions(&w, &src, "cus_DT7cNameOnly").await;
    assert_eq!(cand[0].1.as_deref(), Some(survivor.key.as_str()));
    // Others untouched; the push ran; the events carry the survivor and a newer revision.
    assert_eq!(
        current(&w, &src, "cus_DT7cOther")
            .await
            .unwrap()
            .2
            .as_deref(),
        Some(other.key.as_str())
    );
    assert_eq!(rows(&w, &src, "cus_DT7cOther").await, 1);
    let events = w.events_of("revenue.customer.mapped").await;
    assert_eq!(events.len(), before_events + 2);
    let ev = events
        .iter()
        .rev()
        .find(|e| e["stripe_customer_id"] == CUS)
        .unwrap();
    assert_eq!(ev["old_company_ref"], json!(loser.id.to_string()));
    assert_eq!(ev["new_company_ref"], json!(survivor.id.to_string()));
    assert_eq!(ev["company_method"], "manual");
    let revision_after: Value = sqlx::query_scalar(
        "SELECT to_jsonb(revision_at) FROM revenue.customer_state WHERE stripe_customer_id = $1",
    )
    .bind(CUS)
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert!(revision_after.as_str() > revision_before.as_str());
    assert_eq!(
        ev["revision_at"]
            .as_str()
            .unwrap()
            .parse::<jiff::Timestamp>()
            .unwrap(),
        revision_after
            .as_str()
            .unwrap()
            .parse::<jiff::Timestamp>()
            .unwrap()
    );
    let pushed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM revenue.dict_pushed WHERE table_name = 'customer_links' AND NOT deleted",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(pushed, 3);

    // The moved rows are logged with the merge record: two links, the account company and the
    // candidate.
    let logged: Vec<(String, String)> = sqlx::query_as(
        "SELECT table_name, action FROM revenue.merge_move WHERE merge_record_id = $1 \
         ORDER BY table_name, row_id",
    )
    .bind(p.merge_record_id)
    .fetch_all(w.test.admin())
    .await
    .unwrap();
    assert_eq!(
        logged,
        vec![
            ("account_company".to_owned(), "repointed".to_owned()),
            ("customer_link".to_owned(), "repointed".to_owned()),
            ("customer_link".to_owned(), "repointed".to_owned()),
            ("link_suggestion".to_owned(), "repointed".to_owned()),
        ]
    );
    let log_rows = log_count(&w).await;

    // A redelivery (a new event for the same merge) finds nothing on the loser.
    let rows_before = rows(&w, &src, CUS).await;
    merged_event(&w, &loser, &survivor).await;
    settle(&w).await;
    assert_eq!(rows(&w, &src, CUS).await, rows_before);
    assert_eq!(
        w.events_of("revenue.customer.mapped").await.len(),
        before_events + 2
    );
    assert_eq!(log_count(&w).await, log_rows, "nothing is logged twice");
}

#[tokio::test]
async fn a_merge_naming_an_unknown_company_is_a_no_op() {
    let Some((w, src)) = setup("map_h4b").await else {
        return;
    };
    let known = company(&w, "Acme Robotics").await;
    link(&w, &src, CUS, &known).await;
    let a = company(&w, "Ghost One").await;
    let b = company(&w, "Ghost Two").await;
    graph_merge(&w, &a, &b).await;
    let before = w.events_of("revenue.customer.mapped").await.len();
    merged_event(&w, &a, &b).await;
    settle(&w).await;
    assert_eq!(w.events_of("revenue.customer.mapped").await.len(), before);
    assert_eq!(
        current(&w, &src, CUS).await.unwrap().2.as_deref(),
        Some(known.key.as_str())
    );
}

#[test]
fn the_payload_deserialises_from_the_documented_example() {
    // ADR-0082, "Events (contract, version 1)".
    let example = json!({
        "from": {"id": "0192b1c0-0000-7000-8000-000000000012", "ref": "C-12", "name": "Kestrel Robotics Ltd"},
        "into": {"id": "0192b1c0-0000-7000-8000-000000000007", "ref": "C-7", "name": "Kestrel Robotics"},
        "moved_deals": [{"id": "0192b1c0-0000-7000-8000-000000000040", "ref": "D-40"}],
        "merged_deals": [{"from": {"id": "0192b1c0-0000-7000-8000-000000000041", "ref": "D-41"},
                          "into": {"id": "0192b1c0-0000-7000-8000-000000000038", "ref": "D-38"}}],
        "merge_record": "0192b1c0-0000-7000-8000-0000000000aa"
    });
    let p: CompanyMergedV1 = serde_json::from_value(example.clone()).unwrap();
    assert_eq!(p.from.reference, "C-12");
    assert_eq!(p.into.reference, "C-7");
    assert_eq!(p.moved_deals[0].reference, "D-40");
    assert_eq!(p.merged_deals[0].into.reference, "D-38");
    assert_eq!(serde_json::to_value(&p).unwrap(), example);
}

#[tokio::test]
async fn chained_merges_end_on_the_final_survivor() {
    let Some((w, src)) = setup("map_h4c").await else {
        return;
    };
    let a = company(&w, "Alpha Works").await;
    let b = company(&w, "Alpha Works Group").await;
    let c = company(&w, "Alpha Holdings").await;
    link(&w, &src, CUS, &a).await;
    link(&w, &src, CUS2, &b).await;
    // A is merged into B, and B into C, before the first event is delivered.
    graph_merge(&w, &a, &b).await;
    graph_merge(&w, &b, &c).await;
    // The B -> C event arrives first: B's customer goes to C.
    merged_event(&w, &b, &c).await;
    settle(&w).await;
    assert_eq!(
        current(&w, &src, CUS2).await.unwrap().2.as_deref(),
        Some(c.key.as_str())
    );
    assert_eq!(
        current(&w, &src, CUS).await.unwrap().2.as_deref(),
        Some(a.key.as_str())
    );
    // The parked A -> B event: A's customer must land on C, not on B.
    merged_event(&w, &a, &b).await;
    settle(&w).await;
    let cur = current(&w, &src, CUS).await.unwrap();
    assert_eq!(cur.2.as_deref(), Some(c.key.as_str()));
    let id: Uuid = sqlx::query_scalar(
        "SELECT company_id FROM revenue.customer_link WHERE stripe_customer_id = $1 AND valid_to IS NULL",
    )
    .bind(CUS)
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(id, c.id);
    // A later B -> C delivery changes nothing.
    let (rows_a, events) = (
        rows(&w, &src, CUS).await,
        w.events_of("revenue.customer.mapped").await.len(),
    );
    merged_event(&w, &b, &c).await;
    settle(&w).await;
    assert_eq!(rows(&w, &src, CUS).await, rows_a);
    assert_eq!(w.events_of("revenue.customer.mapped").await.len(), events);
}
