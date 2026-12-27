//! The deterministic fake Stripe (DT7a D12): the endpoints, filters, expansions, invoice lines,
//! idempotency, error bodies, fault scripts, the request log and determinism. The real
//! `StripeClient` is the client wherever it can be.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures_util::TryStreamExt;
use serde_json::Value;
use wrapt_core::time::{Clock, ManualClock, Timestamp};
use wrapt_integrations_stripe::fake::{FakeConfig, FakeStripe, Fault, Fixtures};
use wrapt_integrations_stripe::{IdempotencyKey, ListParams, Resource, StripeClient, StripeError};

const KEY: &str = "sk_test_dt7a_fake_key_0001";

fn clock() -> Arc<dyn Clock> {
    Arc::new(ManualClock::new(
        "2026-10-27T12:30:00Z".parse::<Timestamp>().unwrap(),
    ))
}

async fn fake() -> FakeStripe {
    FakeStripe::start(FakeConfig::default()).await
}

fn client(fake: &FakeStripe) -> StripeClient {
    common::build_client(&fake.base_url(), fake.key(), 1, clock()).client
}

// ---------------------------------------------------------------------------------------------
// A plain HTTP client for headers and bodies the StripeClient does not expose.

struct Resp {
    status: u16,
    headers: http::HeaderMap,
    body: Bytes,
}

impl Resp {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }
}

fn http_client() -> reqwest::Client {
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder().build().unwrap()
}

async fn send(
    fake: &FakeStripe,
    method: reqwest::Method,
    path_and_query: &str,
    auth: Option<&str>,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> Resp {
    let mut req = http_client().request(method, format!("{}{path_and_query}", fake.base_url()));
    if let Some(key) = auth {
        req = req.header("authorization", format!("Bearer {key}"));
    }
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    if let Some(b) = body {
        req = req
            .header("content-type", "application/x-www-form-urlencoded")
            .body(b.to_owned());
    }
    let resp = req.send().await.unwrap();
    Resp {
        status: resp.status().as_u16(),
        headers: resp.headers().clone(),
        body: resp.bytes().await.unwrap(),
    }
}

async fn get(fake: &FakeStripe, path_and_query: &str) -> Resp {
    send(
        fake,
        reqwest::Method::GET,
        path_and_query,
        Some(KEY),
        &[],
        None,
    )
    .await
}

fn ids_of(v: &Value) -> Vec<String> {
    v["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["id"].as_str().unwrap().to_owned())
        .collect()
}

/// The fixtures of `resource` in Stripe's list order: `created` descending, then `id` descending.
fn expected_order(resource: Resource) -> Vec<String> {
    let mut v: Vec<(i64, String)> = Fixtures::acacia()
        .resource(resource)
        .iter()
        .map(|o| {
            // Invoice items have `date`, not `created`.
            let at = o.get("created").or_else(|| o.get("date")).unwrap();
            (at.as_i64().unwrap(), o["id"].as_str().unwrap().to_owned())
        })
        .collect();
    v.sort_by(|a, b| b.cmp(a));
    v.into_iter().map(|(_, id)| id).collect()
}

async fn listed(client: &StripeClient, resource: Resource, params: ListParams) -> Vec<Value> {
    let items: Vec<_> = client
        .list_resource(resource, params)
        .try_collect()
        .await
        .unwrap();
    items
        .into_iter()
        .map(|f| f.value.to_value().unwrap())
        .collect()
}

fn id(v: &Value) -> &str {
    v["id"].as_str().unwrap()
}

// ---------------------------------------------------------------------------------------------
// Lists

#[tokio::test]
async fn top_level_lists_are_ordered_by_created_then_id_descending() {
    let f = fake().await;
    let c = client(&f);
    for r in [
        Resource::Customers,
        Resource::Products,
        Resource::Invoices,
        Resource::Refunds,
        Resource::BalanceTransactions,
        Resource::CheckoutSessions,
        Resource::CreditNotes,
        Resource::InvoiceItems,
        Resource::Events,
    ] {
        let got: Vec<String> = listed(&c, r, ListParams::default())
            .await
            .iter()
            .map(|o| id(o).to_owned())
            .collect();
        assert_eq!(got, expected_order(r), "{r:?}");
    }
}

#[tokio::test]
async fn ties_on_created_break_by_id_descending() {
    let f = fake().await;
    for n in 1..=3 {
        f.insert(
            Resource::Products,
            serde_json::json!({"id": format!("prod_tie{n}"), "object": "product", "created": 1_900_000_000}),
        );
    }
    let v = get(&f, "/v1/products?limit=3").await.json();
    assert_eq!(ids_of(&v), ["prod_tie3", "prod_tie2", "prod_tie1"]);
}

#[tokio::test]
async fn limit_has_more_and_starting_after() {
    let f = fake().await;
    let all = expected_order(Resource::Customers);
    let first = get(&f, "/v1/customers?limit=2").await.json();
    assert_eq!(first["object"], "list");
    assert_eq!(first["url"], "/v1/customers");
    assert_eq!(first["has_more"], true);
    assert_eq!(ids_of(&first), all[..2]);
    let second = get(
        &f,
        &format!("/v1/customers?limit=2&starting_after={}", all[1]),
    )
    .await
    .json();
    assert_eq!(ids_of(&second), all[2..]);
    assert_eq!(second["has_more"], false);
    // The default page is 10; 0 and 101 are refused like Stripe does.
    assert_eq!(get(&f, "/v1/customers?limit=0").await.status, 400);
    assert_eq!(get(&f, "/v1/customers?limit=101").await.status, 400);
    let unknown = get(&f, "/v1/customers?starting_after=cus_nope").await;
    assert_eq!(unknown.status, 400);
    assert_eq!(unknown.json()["error"]["code"], "resource_missing");
    // The client's pages with limit 2 give every customer once.
    let c = client(&f);
    let got = listed(
        &c,
        Resource::Customers,
        ListParams {
            limit: Some(2),
            ..ListParams::default()
        },
    )
    .await;
    assert_eq!(
        got.iter().map(|o| id(o).to_owned()).collect::<Vec<_>>(),
        all
    );
}

#[tokio::test]
async fn created_windows() {
    let f = fake().await;
    let fixtures = Fixtures::acacia();
    let mut created: Vec<i64> = fixtures
        .resource(Resource::Customers)
        .iter()
        .map(|o| o["created"].as_i64().unwrap())
        .collect();
    created.sort_unstable();
    let mid = created[1];
    let count = |v: Value| v["data"].as_array().unwrap().len();
    let q = |op: &str| format!("/v1/customers?created[{op}]={mid}");
    assert_eq!(count(get(&f, &q("gt")).await.json()), 1);
    assert_eq!(count(get(&f, &q("gte")).await.json()), 2);
    assert_eq!(count(get(&f, &q("lt")).await.json()), 1);
    assert_eq!(count(get(&f, &q("lte")).await.json()), 2);
    let both = get(
        &f,
        &format!(
            "/v1/customers?created[gte]={}&created[lt]={}",
            created[0], created[2]
        ),
    )
    .await
    .json();
    assert_eq!(count(both), 2);
    // The client's window.
    let c = client(&f);
    let got = listed(
        &c,
        Resource::Customers,
        ListParams {
            created_gte: Some(mid),
            created_lt: Some(created[2]),
            ..ListParams::default()
        },
    )
    .await;
    assert_eq!(got.len(), 1);
    assert_eq!(got[0]["created"], mid);
}

#[tokio::test]
async fn subscriptions_exclude_canceled_unless_status_all() {
    let f = fake().await;
    let default = get(&f, "/v1/subscriptions").await.json();
    assert_eq!(default["data"].as_array().unwrap().len(), 2);
    assert!(
        default["data"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["status"] != "canceled")
    );
    let all = get(&f, "/v1/subscriptions?status=all").await.json();
    assert_eq!(all["data"].as_array().unwrap().len(), 3);
    let canceled = get(&f, "/v1/subscriptions?status=canceled").await.json();
    assert_eq!(canceled["data"].as_array().unwrap().len(), 1);
    // The catalogue's list sends status=all.
    let c = client(&f);
    assert_eq!(
        listed(&c, Resource::Subscriptions, ListParams::default())
            .await
            .len(),
        3
    );
}

#[tokio::test]
async fn subscription_items_by_subscription_and_refunds_by_charge() {
    let f = fake().await;
    let c = client(&f);
    let items: Vec<_> = c
        .list_subscription_items("sub_DT7aFixture0001", ListParams::default())
        .try_collect()
        .await
        .unwrap();
    assert_eq!(items.len(), 2);
    for i in &items {
        assert_eq!(
            i.value.to_value().unwrap()["subscription"],
            "sub_DT7aFixture0001"
        );
    }
    let none: Vec<_> = c
        .list_subscription_items("sub_unknown", ListParams::default())
        .try_collect()
        .await
        .unwrap();
    assert!(none.is_empty());
    // Stripe requires the parameter.
    let missing = get(&f, "/v1/subscription_items").await;
    assert_eq!(missing.status, 400);
    assert_eq!(missing.json()["error"]["code"], "parameter_missing");

    let all: Vec<_> = c
        .list_refunds(None, ListParams::default())
        .try_collect()
        .await
        .unwrap();
    let of_charge: Vec<_> = c
        .list_refunds(Some("ch_DT7aFixture0003"), ListParams::default())
        .try_collect()
        .await
        .unwrap();
    assert_eq!(all.len(), 3);
    assert_eq!(of_charge.len(), 2);
    for r in of_charge {
        assert_eq!(r.value.to_value().unwrap()["charge"], "ch_DT7aFixture0003");
    }
}

#[tokio::test]
async fn events_filter_by_type_and_refuse_more_than_20() {
    let f = fake().await;
    let c = client(&f);
    let got: Vec<_> = c
        .list_events(None, &["invoice.paid"])
        .try_collect()
        .await
        .unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].value.to_value().unwrap()["type"], "invoice.paid");
    let wildcard: Vec<_> = c
        .list_events(
            None,
            &["customer.subscription.*", "checkout.session.completed"],
        )
        .try_collect()
        .await
        .unwrap();
    let types: Vec<String> = wildcard
        .iter()
        .map(|e| {
            e.value.to_value().unwrap()["type"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(types.len(), 4, "{types:?}");
    assert!(
        types
            .iter()
            .all(|t| t.starts_with("customer.subscription.") || t == "checkout.session.completed")
    );
    // `created[gte]`.
    let late: Vec<_> = c
        .list_events(Some(i64::MAX), &["invoice.paid"])
        .try_collect()
        .await
        .unwrap();
    assert!(late.is_empty());
    // 21 types is a 400, as at Stripe (the client refuses it locally, so go around it).
    let many: String = (0..21).map(|n| format!("&types[]=t.n{n}")).collect();
    let resp = get(&f, &format!("/v1/events?limit=1{many}")).await;
    assert_eq!(resp.status, 400);
    assert_eq!(resp.json()["error"]["type"], "invalid_request_error");
    let twenty: String = (0..20).map(|n| format!("&types[]=t.n{n}")).collect();
    assert_eq!(
        get(&f, &format!("/v1/events?limit=1{twenty}")).await.status,
        200
    );
}

// ---------------------------------------------------------------------------------------------
// Expansions

#[tokio::test]
async fn prices_carry_tiers_only_when_expanded() {
    let f = fake().await;
    let plain = get(&f, "/v1/prices").await.json();
    assert!(
        plain["data"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p.get("tiers").is_none())
    );
    let expanded = get(&f, "/v1/prices?expand[]=data.tiers").await.json();
    let tiered = expanded["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| id(p) == "price_DT7aFixture0002")
        .unwrap();
    assert_eq!(tiered["tiers"].as_array().unwrap().len(), 3);
    // Retrieve: `expand[]=tiers`.
    let r = get(&f, "/v1/prices/price_DT7aFixture0002").await.json();
    assert!(r.get("tiers").is_none());
    let r = get(&f, "/v1/prices/price_DT7aFixture0002?expand[]=tiers")
        .await
        .json();
    assert_eq!(r["tiers"].as_array().unwrap().len(), 3);
    // The client: lists and retrieves with the catalogue's defaults expand; a bare retrieve does not.
    let c = client(&f);
    let listed = listed(&c, Resource::Prices, ListParams::default()).await;
    assert!(listed.iter().any(|p| p.get("tiers").is_some()));
    let got = c
        .retrieve_resource(Resource::Prices, "price_DT7aFixture0002")
        .await
        .unwrap()
        .unwrap();
    assert!(got.value.to_value().unwrap().get("tiers").is_some());
    let bare = c
        .retrieve("/v1/prices/price_DT7aFixture0002", &[])
        .await
        .unwrap()
        .unwrap();
    assert!(bare.value.to_value().unwrap().get("tiers").is_none());
}

#[tokio::test]
async fn currency_options_and_their_tiers_are_hidden_unless_expanded() {
    let f = fake().await;
    let price = "price_DT7aFixture0006";
    let plain = get(&f, &format!("/v1/prices/{price}")).await.json();
    assert!(plain.get("tiers").is_none() && plain.get("currency_options").is_none());
    let opts = get(&f, &format!("/v1/prices/{price}?expand[]=currency_options"))
        .await
        .json();
    assert!(opts["currency_options"]["eur"].get("tiers").is_none());
    assert!(opts.get("tiers").is_none());
    let nested = get(
        &f,
        &format!("/v1/prices/{price}?expand[]=tiers&expand[]=currency_options&expand[]=currency_options.eur.tiers"),
    )
    .await
    .json();
    let eur = nested["currency_options"]["eur"]["tiers"]
        .as_array()
        .unwrap();
    let usd = nested["tiers"].as_array().unwrap();
    assert_eq!(eur.len(), usd.len());
    assert_ne!(eur[0]["unit_amount"], usd[0]["unit_amount"]);
    // Only the asked code is expanded.
    assert!(nested["currency_options"].as_object().unwrap().len() >= 2);
    let only = get(
        &f,
        &format!("/v1/prices/{price}?expand[]=currency_options.eur.tiers"),
    )
    .await
    .json();
    assert!(only["currency_options"]["eur"].get("tiers").is_some());
    assert!(only["currency_options"]["gbp"].get("tiers").is_none());
    // Lists use the `data.` prefix.
    let list = get(&f, "/v1/prices?expand[]=data.currency_options")
        .await
        .json();
    let listed = list["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| id(p) == price)
        .unwrap();
    assert!(listed["currency_options"]["eur"].get("tiers").is_none());
    let list = get(
        &f,
        "/v1/prices?expand[]=data.tiers&expand[]=data.currency_options&expand[]=data.currency_options.eur.tiers",
    )
    .await
    .json();
    let listed = list["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| id(p) == price)
        .unwrap();
    assert!(listed["currency_options"]["eur"].get("tiers").is_some());
    // A flat price with options has them when expanded.
    let flat = get(
        &f,
        "/v1/prices/price_DT7aFixture0005?expand[]=currency_options",
    )
    .await
    .json();
    assert!(flat["currency_options"]["eur"]["unit_amount"].is_number());
}

#[tokio::test]
async fn price_and_product_lists_honour_the_active_filter() {
    let f = fake().await;
    let all = ids_of(&get(&f, "/v1/prices?limit=100").await.json());
    let active = ids_of(&get(&f, "/v1/prices?limit=100&active=true").await.json());
    let inactive = ids_of(&get(&f, "/v1/prices?limit=100&active=false").await.json());
    assert_eq!(inactive, vec!["price_DT7aFixture0007".to_owned()]);
    assert!(!active.contains(&"price_DT7aFixture0007".to_owned()));
    assert_eq!(active.len() + inactive.len(), all.len());
    let archived = ids_of(&get(&f, "/v1/products?active=false").await.json());
    assert_eq!(archived, vec!["prod_DT7aFixture0004".to_owned()]);
}

#[tokio::test]
async fn fixture_catalog_covers_every_kind_of_price() {
    let f = fake().await;
    let r = get(&f, "/v1/prices?limit=100&expand[]=data.tiers")
        .await
        .json();
    let by = |n: &str| {
        r["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| id(p) == n)
            .unwrap()
            .clone()
    };
    assert_eq!(by("price_DT7aFixture0007")["active"], false);
    assert_eq!(
        by("price_DT7aFixture0008")["recurring"]["usage_type"],
        "metered"
    );
    assert!(by("price_DT7aFixture0009")["custom_unit_amount"].is_object());
    assert_eq!(by("price_DT7aFixture0004")["type"], "one_time");
    assert_eq!(by("price_DT7aFixture0006")["tiers_mode"], "graduated");
    let seats = get(&f, "/v1/products/prod_DT7aFixture0002").await.json();
    assert_eq!(seats["unit_label"], "seat");
}

#[tokio::test]
async fn charges_carry_the_balance_transaction_id_unless_expanded() {
    let f = fake().await;
    let plain = get(&f, "/v1/charges").await.json();
    for ch in plain["data"].as_array().unwrap() {
        assert!(ch["balance_transaction"].is_string() || ch["balance_transaction"].is_null());
    }
    let c = client(&f);
    let expanded = listed(&c, Resource::Charges, ListParams::default()).await;
    let first = expanded
        .iter()
        .find(|ch| id(ch) == "ch_DT7aFixture0001")
        .unwrap();
    assert_eq!(
        first["balance_transaction"]["object"],
        "balance_transaction"
    );
    assert_eq!(first["balance_transaction"]["id"], "txn_DT7aFixture0001");
    // A failed charge has none to expand.
    let failed = expanded
        .iter()
        .find(|ch| id(ch) == "ch_DT7aFixture0004")
        .unwrap();
    assert!(failed["balance_transaction"].is_null());
    let one = c
        .retrieve_resource(Resource::Charges, "ch_DT7aFixture0001")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        one.value.to_value().unwrap()["balance_transaction"]["object"],
        "balance_transaction"
    );
    let bare = c
        .retrieve("/v1/charges/ch_DT7aFixture0001", &[])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        bare.value.to_value().unwrap()["balance_transaction"],
        "txn_DT7aFixture0001"
    );
    let list_expand_as_retrieve = get(
        &f,
        "/v1/charges/ch_DT7aFixture0001?expand[]=balance_transaction",
    )
    .await
    .json();
    assert_eq!(
        list_expand_as_retrieve["balance_transaction"]["object"],
        "balance_transaction"
    );
}

// ---------------------------------------------------------------------------------------------
// Invoice lines

#[tokio::test]
async fn the_long_invoice_reads_back_as_the_fixture_sequence() {
    let f = fake().await;
    let c = client(&f);
    let fixtures = Fixtures::acacia();
    let want = fixtures.invoice_lines("in_DT7aFixture0002");
    assert!(want.len() > 10);

    let invoice = c
        .retrieve_resource(Resource::Invoices, "in_DT7aFixture0002")
        .await
        .unwrap()
        .unwrap();
    let embedded = invoice.value.to_value().unwrap();
    assert_eq!(embedded["lines"]["data"].as_array().unwrap().len(), 10);
    assert_eq!(embedded["lines"]["has_more"], true);

    let lines: Vec<_> = c.invoice_lines(&invoice).try_collect().await.unwrap();
    let got: Vec<Value> = lines.iter().map(|l| l.value.to_value().unwrap()).collect();
    assert_eq!(got, want, "no line skipped, repeated or reordered");
    let got_ids: Vec<&str> = got.iter().map(id).collect();
    let mut unique = got_ids.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(unique.len(), got_ids.len());

    // The continuation started after the 10th embedded line.
    let log = f.requests();
    let cont: Vec<_> = log
        .iter()
        .filter(|r| r.path == "/v1/invoices/in_DT7aFixture0002/lines")
        .collect();
    assert_eq!(cont.len(), 1);
    assert!(
        cont[0]
            .query
            .contains(&("starting_after".to_owned(), id(&want[9]).to_owned()))
    );

    // The list of invoices embeds the same first page.
    let list = get(&f, "/v1/invoices").await.json();
    let in_list = list["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| id(i) == "in_DT7aFixture0002")
        .unwrap();
    assert_eq!(in_list["lines"], embedded["lines"]);

    // Short invoices need no continuation.
    let short = c
        .retrieve_resource(Resource::Invoices, "in_DT7aFixture0003")
        .await
        .unwrap()
        .unwrap();
    let before = f.requests().len();
    let short_lines: Vec<_> = c.invoice_lines(&short).try_collect().await.unwrap();
    assert_eq!(short_lines.len(), 2);
    assert_eq!(f.requests().len(), before);
}

#[tokio::test]
async fn the_lines_endpoint_pages_one_sequence_in_fixture_order() {
    let f = fake().await;
    let want = Fixtures::acacia().invoice_lines("in_DT7aFixture0002");
    let mut got: Vec<String> = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let q = after
            .as_ref()
            .map_or_else(String::new, |a| format!("&starting_after={a}"));
        let page = get(
            &f,
            &format!("/v1/invoices/in_DT7aFixture0002/lines?limit=3{q}"),
        )
        .await
        .json();
        assert_eq!(page["url"], "/v1/invoices/in_DT7aFixture0002/lines");
        got.extend(ids_of(&page));
        if page["has_more"] != true {
            break;
        }
        after = got.last().cloned();
    }
    assert_eq!(
        got,
        want.iter().map(|l| id(l).to_owned()).collect::<Vec<_>>()
    );
    let missing = get(&f, "/v1/invoices/in_nope/lines").await;
    assert_eq!(missing.status, 404);
}

#[tokio::test]
async fn an_inserted_invoice_gets_its_page_from_the_sequence() {
    let f = fake().await;
    f.insert(
        Resource::Invoices,
        serde_json::json!({"id": "in_added", "object": "invoice", "created": 1_900_000_000, "customer": "cus_x"}),
    );
    let lines: Vec<Value> = (1..=12)
        .map(|n| serde_json::json!({"id": format!("il_added{n:02}"), "object": "line_item"}))
        .collect();
    f.set_invoice_lines("in_added", lines);
    let c = client(&f);
    let inv = c
        .retrieve_resource(Resource::Invoices, "in_added")
        .await
        .unwrap()
        .unwrap();
    let v = inv.value.to_value().unwrap();
    assert_eq!(v["lines"]["data"].as_array().unwrap().len(), 10);
    assert_eq!(v["lines"]["has_more"], true);
    let all: Vec<_> = c.invoice_lines(&inv).try_collect().await.unwrap();
    let got: Vec<String> = all
        .iter()
        .map(|l| l.value.id().unwrap().to_owned())
        .collect();
    assert_eq!(got.len(), 12);
    assert_eq!(got[11], "il_added12");
}

// ---------------------------------------------------------------------------------------------
// POST /v1/customers

fn form(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

#[tokio::test]
async fn post_customers_replays_with_the_same_key_and_params() {
    let f = fake().await;
    let c = client(&f);
    let key = IdempotencyKey::new("dt7a-key-1").unwrap();
    let params = form(&[
        ("email", "new.person@acme.example"),
        ("name", "New Person"),
        ("metadata[wrapt_contract]", "dt7a"),
    ]);
    let first = c.post_form("/v1/customers", &params, &key).await.unwrap();
    assert!(!first.replayed);
    let v = first.value.to_value().unwrap();
    assert_eq!(v["object"], "customer");
    assert_eq!(v["email"], "new.person@acme.example");
    assert_eq!(v["metadata"]["wrapt_contract"], "dt7a");
    assert_eq!(v["livemode"], false);
    assert_eq!(v["created"], FakeConfig::default().created_at);
    assert_eq!(v["id"], "cus_DT7aCreated0001");

    let again = c.post_form("/v1/customers", &params, &key).await.unwrap();
    assert!(again.replayed);
    assert_eq!(again.value.bytes(), first.value.bytes());

    // Another key creates the next customer, from the counter.
    let other = c
        .post_form(
            "/v1/customers",
            &params,
            &IdempotencyKey::new("dt7a-key-2").unwrap(),
        )
        .await
        .unwrap();
    assert!(!other.replayed);
    assert_eq!(other.value.id(), Some("cus_DT7aCreated0002"));

    // It is stored: retrievable and listed (created ties with nothing later).
    let got = c
        .retrieve_resource(Resource::Customers, "cus_DT7aCreated0001")
        .await
        .unwrap();
    assert!(got.is_some());
    assert_eq!(
        listed(&c, Resource::Customers, ListParams::default())
            .await
            .len(),
        5
    );
    // The replay did not create a third.
    assert!(
        c.retrieve_resource(Resource::Customers, "cus_DT7aCreated0003")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn the_same_key_with_other_params_is_an_idempotency_error() {
    let f = fake().await;
    let c = client(&f);
    let key = IdempotencyKey::new("dt7a-key-3").unwrap();
    c.post_form("/v1/customers", &form(&[("name", "One")]), &key)
        .await
        .unwrap();
    let err = c
        .post_form("/v1/customers", &form(&[("name", "Two")]), &key)
        .await
        .unwrap_err();
    match err {
        StripeError::InvalidRequest(d) => {
            assert_eq!(d.status, Some(400));
            assert_eq!(d.error_type.as_deref(), Some("idempotency_error"));
        }
        other => panic!("{other:?}"),
    }
    let raw = send(
        &f,
        reqwest::Method::POST,
        "/v1/customers",
        Some(KEY),
        &[("idempotency-key", "dt7a-key-3")],
        Some("name=Two"),
    )
    .await;
    assert_eq!(raw.status, 400);
    assert_eq!(raw.json()["error"]["type"], "idempotency_error");
    // Parameter order does not matter.
    let a = send(
        &f,
        reqwest::Method::POST,
        "/v1/customers",
        Some(KEY),
        &[("idempotency-key", "k-order")],
        Some("name=A&email=a%40b.example"),
    )
    .await;
    let b = send(
        &f,
        reqwest::Method::POST,
        "/v1/customers",
        Some(KEY),
        &[("idempotency-key", "k-order")],
        Some("email=a%40b.example&name=A"),
    )
    .await;
    assert_eq!(a.status, 200);
    assert_eq!(b.header("idempotent-replayed"), Some("true"));
    assert_eq!(a.body, b.body);
}

#[tokio::test]
async fn other_post_paths_are_not_found() {
    let f = fake().await;
    let r = send(
        &f,
        reqwest::Method::POST,
        "/v1/products",
        Some(KEY),
        &[("idempotency-key", "k")],
        Some("name=x"),
    )
    .await;
    assert_eq!(r.status, 404);
}

// ---------------------------------------------------------------------------------------------
// Errors and headers

#[tokio::test]
async fn a_wrong_key_is_a_401_with_stripes_error_body() {
    let f = fake().await;
    let wrong = common::build_client(&f.base_url(), "sk_test_dt7a_wrong_key_0003", 1, clock());
    let err = wrong
        .client
        .retrieve("/v1/customers/cus_DT7aFixture0001", &[])
        .await
        .unwrap_err();
    assert!(matches!(err, StripeError::Unauthorized(_)), "{err:?}");
    let raw = send(
        &f,
        reqwest::Method::GET,
        "/v1/customers",
        Some("sk_test_nope"),
        &[],
        None,
    )
    .await;
    assert_eq!(raw.status, 401);
    let body = raw.json();
    assert_eq!(body["error"]["type"], "invalid_request_error");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("Invalid API Key")
    );
    assert!(
        !String::from_utf8_lossy(&raw.body).contains("nope"),
        "the key is never echoed"
    );
    let none = send(&f, reqwest::Method::GET, "/v1/customers", None, &[], None).await;
    assert_eq!(none.status, 401);
}

#[tokio::test]
async fn a_missing_object_is_a_404_resource_missing() {
    let f = fake().await;
    let raw = get(&f, "/v1/customers/cus_nope").await;
    assert_eq!(raw.status, 404);
    let e = raw.json();
    assert_eq!(e["error"]["code"], "resource_missing");
    assert_eq!(e["error"]["type"], "invalid_request_error");
    assert_eq!(get(&f, "/v1/nothing_here").await.status, 404);
    let c = client(&f);
    assert!(
        c.retrieve_resource(Resource::Customers, "cus_nope")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn the_stripe_version_header_echoes_the_requests() {
    let f = fake().await;
    let r = send(
        &f,
        reqwest::Method::GET,
        "/v1/customers",
        Some(KEY),
        &[("stripe-version", "2020-08-27")],
        None,
    )
    .await;
    assert_eq!(r.header("stripe-version"), Some("2020-08-27"));
    // Errors carry it too.
    let e = send(
        &f,
        reqwest::Method::GET,
        "/v1/customers/x",
        Some(KEY),
        &[("stripe-version", "2020-08-27")],
        None,
    )
    .await;
    assert_eq!(e.header("stripe-version"), Some("2020-08-27"));
    // Through the client: the pinned version comes back as the served version.
    let c = client(&f);
    let got = c
        .retrieve("/v1/customers/cus_DT7aFixture0001", &[])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got.served_version.as_deref(), Some("2024-11-20.acacia"));
    assert!(got.request_id.as_deref().unwrap().starts_with("req_"));
}

// ---------------------------------------------------------------------------------------------
// Fault scripts

#[tokio::test]
async fn a_rate_limit_fault_is_retried_and_counted_by_reason() {
    let f = fake().await;
    f.inject(
        "/v1/customers",
        vec![Fault::RateLimited {
            reason: "rate_limit".to_owned(),
            retry_after: Duration::from_secs(1),
        }],
    );
    let built = common::build_client(&f.base_url(), f.key(), 2, clock());
    let started = std::time::Instant::now();
    let got = built
        .client
        .retrieve("/v1/customers/cus_DT7aFixture0001", &[])
        .await
        .unwrap();
    assert!(got.is_some());
    assert!(
        started.elapsed() >= Duration::from_millis(900),
        "Retry-After was honoured"
    );
    let m = built.metrics.snapshot();
    assert_eq!(m.rate_limited.get("rate_limit"), Some(&1));
    assert_eq!(m.retries, 1);
    assert_eq!(m.requests.get("4xx"), Some(&1));
    assert_eq!(f.requests().len(), 2);
}

#[tokio::test]
async fn an_exhausted_rate_limit_script_reports_the_reason() {
    let f = fake().await;
    let limited = || Fault::RateLimited {
        reason: "concurrency".to_owned(),
        retry_after: Duration::from_secs(60),
    };
    f.inject("/v1/", vec![limited()]);
    let built = common::build_client(&f.base_url(), f.key(), 2, clock());
    let err = built
        .client
        .retrieve("/v1/customers/cus_DT7aFixture0001", &[])
        .await
        .unwrap_err();
    match err {
        StripeError::RateLimited {
            retry_after,
            reason,
            ..
        } => {
            assert_eq!(retry_after, Duration::from_secs(60));
            assert_eq!(reason.as_deref(), Some("concurrency"));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        built.metrics.snapshot().rate_limited.get("concurrency"),
        Some(&1)
    );
}

#[tokio::test]
async fn server_errors_are_retried_in_script_order() {
    let f = fake().await;
    f.inject(
        "/v1/customers",
        vec![Fault::ServerError(503), Fault::ServerError(409)],
    );
    let built = common::build_client(&f.base_url(), f.key(), 3, clock());
    let got = built
        .client
        .retrieve("/v1/customers/cus_DT7aFixture0001", &[])
        .await
        .unwrap();
    assert!(got.is_some());
    let m = built.metrics.snapshot();
    assert_eq!(m.requests.get("5xx"), Some(&1));
    assert_eq!(m.requests.get("4xx"), Some(&1));
    assert_eq!(m.requests.get("2xx"), Some(&1));
    assert_eq!(m.retries, 2);
}

#[tokio::test]
async fn should_retry_false_stops_the_retries_and_true_allows_them() {
    let f = fake().await;
    f.inject("/v1/charges", vec![Fault::ShouldRetry(false)]);
    let built = common::build_client(&f.base_url(), f.key(), 3, clock());
    let err = built
        .client
        .retrieve("/v1/charges/ch_DT7aFixture0001", &[])
        .await
        .unwrap_err();
    assert!(matches!(err, StripeError::Transient(_)), "{err:?}");
    assert_eq!(f.requests().len(), 1);
    f.inject("/v1/charges", vec![Fault::ShouldRetry(true)]);
    let ok = built
        .client
        .retrieve("/v1/charges/ch_DT7aFixture0001", &[])
        .await
        .unwrap();
    assert!(ok.is_some());
    assert_eq!(f.requests().len(), 3);
}

#[tokio::test]
async fn scripts_are_per_prefix_and_consumed_in_order() {
    let f = fake().await;
    f.inject(
        "/v1/refunds",
        vec![Fault::ServerError(500), Fault::ShouldRetry(false)],
    );
    let built = common::build_client(&f.base_url(), f.key(), 3, clock());
    // Another prefix is untouched.
    assert!(
        built
            .client
            .retrieve("/v1/customers/cus_DT7aFixture0001", &[])
            .await
            .unwrap()
            .is_some()
    );
    // First fault retried, second ends the call.
    let err = built
        .client
        .retrieve("/v1/refunds/re_DT7aFixture0001", &[])
        .await
        .unwrap_err();
    assert!(matches!(err, StripeError::Transient(_)));
    let refunds = f
        .requests()
        .iter()
        .filter(|r| r.path.starts_with("/v1/refunds"))
        .count();
    assert_eq!(refunds, 2);
    // The script is spent: the next call works.
    assert!(
        built
            .client
            .retrieve("/v1/refunds/re_DT7aFixture0001", &[])
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn a_dropped_connection_is_a_transient_failure_that_is_retried() {
    let f = fake().await;
    f.inject("/v1/products", vec![Fault::Drop]);
    let built = common::build_client(&f.base_url(), f.key(), 2, clock());
    let got = built
        .client
        .retrieve("/v1/products/prod_DT7aFixture0001", &[])
        .await
        .unwrap();
    assert!(got.is_some());
    let m = built.metrics.snapshot();
    assert_eq!(m.requests.get("error"), Some(&1));
    assert_eq!(m.retries, 1);
    f.inject("/v1/products", vec![Fault::Drop, Fault::Drop, Fault::Drop]);
    let one = common::build_client(&f.base_url(), f.key(), 0, clock());
    let err = one
        .client
        .retrieve("/v1/products/prod_DT7aFixture0001", &[])
        .await
        .unwrap_err();
    assert!(matches!(err, StripeError::Transient(_)), "{err:?}");
}

// ---------------------------------------------------------------------------------------------
// The request log and determinism

#[tokio::test]
async fn the_request_log_records_each_request() {
    let f = fake().await;
    let c = client(&f);
    let _ = listed(
        &c,
        Resource::Customers,
        ListParams {
            limit: Some(2),
            ..ListParams::default()
        },
    )
    .await;
    c.post_form(
        "/v1/customers",
        &form(&[("name", "Logged")]),
        &IdempotencyKey::new("log-key").unwrap(),
    )
    .await
    .unwrap();
    let wrong = send(
        &f,
        reqwest::Method::GET,
        "/v1/products",
        Some("nope"),
        &[("stripe-version", "2020-01-01")],
        None,
    )
    .await;
    assert_eq!(wrong.status, 401);

    let log = f.requests();
    assert_eq!(log.len(), 4, "{log:?}");
    assert_eq!(log[0].method, "GET");
    assert_eq!(log[0].path, "/v1/customers");
    assert!(log[0].query.contains(&("limit".to_owned(), "2".to_owned())));
    assert_eq!(log[0].stripe_version.as_deref(), Some("2024-11-20.acacia"));
    assert_eq!(log[0].idempotency_key, None);
    assert!(log[0].authorized);
    assert!(log[1].query.iter().any(|(k, _)| k == "starting_after"));
    assert_eq!(log[2].method, "POST");
    assert_eq!(log[2].idempotency_key.as_deref(), Some("log-key"));
    assert_eq!(log[3].path, "/v1/products");
    assert_eq!(log[3].stripe_version.as_deref(), Some("2020-01-01"));
    assert!(!log[3].authorized);
}

async fn script(f: &FakeStripe) -> Vec<(u16, Option<String>, Option<String>, Bytes)> {
    let mut out = Vec::new();
    let mut push = |r: Resp| {
        out.push((
            r.status,
            r.header("request-id").map(str::to_owned),
            r.header("idempotent-replayed").map(str::to_owned),
            r.body,
        ));
    };
    push(get(f, "/v1/customers?limit=2").await);
    push(get(f, "/v1/invoices/in_DT7aFixture0002").await);
    push(
        get(
            f,
            "/v1/invoices/in_DT7aFixture0002/lines?limit=4&starting_after=il_DT7aFixture0004",
        )
        .await,
    );
    push(get(f, "/v1/customers/cus_nope").await);
    for _ in 0..2 {
        push(
            send(
                f,
                reqwest::Method::POST,
                "/v1/customers",
                Some(KEY),
                &[("idempotency-key", "det")],
                Some("name=Det&email=det%40acme.example"),
            )
            .await,
        );
    }
    out
}

#[tokio::test]
async fn two_fakes_given_the_same_calls_answer_with_identical_bytes() {
    let a = script(&fake().await).await;
    let b = script(&fake().await).await;
    assert_eq!(a, b);
    assert_eq!(a[5].2.as_deref(), Some("true"));
}

#[tokio::test]
async fn the_server_stops_when_the_fake_is_dropped() {
    let f = fake().await;
    let base = f.base_url();
    assert_eq!(get(&f, "/v1/customers?limit=1").await.status, 200);
    drop(f);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let r = http_client()
        .get(format!("{base}/v1/customers"))
        .send()
        .await;
    assert!(r.is_err());
}

#[tokio::test]
async fn an_inserted_object_is_served() {
    let f = fake().await;
    f.insert(
        Resource::Customers,
        serde_json::json!({"id": "cus_added", "object": "customer", "created": 1_950_000_000, "email": "added@acme.example"}),
    );
    assert_eq!(f.ids(Resource::Customers)[0], "cus_added");
    let c = client(&f);
    let got = c
        .retrieve_resource(Resource::Customers, "cus_added")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got.value.id(), Some("cus_added"));
    let v = get(&f, "/v1/customers?limit=1").await.json();
    assert_eq!(ids_of(&v), ["cus_added"]);
}
