//! The fictional fixtures (DT7a D13): fictional hosts only, the right `object` per file, the
//! acacia markers, every D4 resource, one event per subscribed family and a long invoice whose
//! lines continue where the embedded page stops.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::Value;
use wrapt_integrations_stripe::fake::{ACACIA_FILES, EVENT_FILES, Fixtures};
use wrapt_integrations_stripe::{DEFAULT_API_VERSION, Resource};

fn all_strings(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) => out.push(s.clone()),
        Value::Array(a) => a.iter().for_each(|x| all_strings(x, out)),
        Value::Object(m) => m.values().for_each(|x| all_strings(x, out)),
        _ => {}
    }
}

fn every_file() -> Vec<(&'static str, Value)> {
    ACACIA_FILES
        .iter()
        .chain(EVENT_FILES.iter())
        .map(|(n, t)| (*n, serde_json::from_str(t).unwrap()))
        .collect()
}

fn host_of(url: &str) -> &str {
    let rest = url.split_once("://").unwrap().1;
    let authority = rest.split(['/', '?', '#']).next().unwrap();
    let authority = authority.rsplit('@').next().unwrap();
    authority.split(':').next().unwrap()
}

#[test]
fn every_file_is_a_json_array() {
    for (name, v) in every_file() {
        assert!(v.is_array(), "{name}");
    }
}

#[test]
fn every_email_is_on_an_example_domain() {
    let mut seen = 0;
    for (name, v) in every_file() {
        let mut strings = Vec::new();
        all_strings(&v, &mut strings);
        for s in strings.iter().filter(|s| s.contains('@')) {
            seen += 1;
            let domain = s.rsplit('@').next().unwrap();
            assert!(
                domain.ends_with(".example") && !s.contains(' '),
                "{name}: {s}"
            );
        }
    }
    assert!(seen > 10, "the fixtures have emails to check");
}

#[test]
fn every_absolute_url_host_ends_with_example() {
    let mut seen = 0;
    for (name, v) in every_file() {
        let mut strings = Vec::new();
        all_strings(&v, &mut strings);
        for s in strings
            .iter()
            .filter(|s| s.contains("http://") || s.contains("https://"))
        {
            seen += 1;
            assert!(
                s.starts_with("http://") || s.starts_with("https://"),
                "{name}: a URL inside text: {s}"
            );
            assert!(host_of(s).ends_with(".example"), "{name}: {s}");
        }
    }
    assert!(seen > 10, "the fixtures have URLs to check");
}

#[test]
fn nothing_is_live_and_ids_are_fixture_ids() {
    fn walk(name: &str, v: &Value) {
        match v {
            Value::Object(m) => {
                if let Some(Value::Bool(live)) = m.get("livemode") {
                    assert!(!live, "{name}: livemode");
                }
                m.values().for_each(|x| walk(name, x));
            }
            Value::Array(a) => a.iter().for_each(|x| walk(name, x)),
            _ => {}
        }
    }
    for (name, v) in every_file() {
        walk(name, &v);
    }
    let f = Fixtures::acacia();
    for r in [Resource::Customers, Resource::Invoices, Resource::Charges] {
        for o in f.resource(r) {
            assert!(o["id"].as_str().unwrap().contains("DT7aFixture"), "{o}");
        }
    }
}

#[test]
fn each_file_holds_objects_of_its_own_kind() {
    let expect = [
        ("customers.json", "customer"),
        ("products.json", "product"),
        ("prices.json", "price"),
        ("subscriptions.json", "subscription"),
        ("subscription_items.json", "subscription_item"),
        ("invoices.json", "invoice"),
        ("invoiceitems.json", "invoiceitem"),
        ("charges.json", "charge"),
        ("refunds.json", "refund"),
        ("credit_notes.json", "credit_note"),
        ("balance_transactions.json", "balance_transaction"),
        ("checkout_sessions.json", "checkout.session"),
    ];
    for (file, object) in expect {
        let text = ACACIA_FILES.iter().find(|(n, _)| *n == file).unwrap().1;
        let items: Vec<Value> = serde_json::from_str(text).unwrap();
        assert!(!items.is_empty(), "{file}");
        for o in items {
            assert_eq!(o["object"], object, "{file}");
            assert!(o["id"].is_string(), "{file}");
        }
    }
    // The line file is `{invoice, data: [line_item]}` entries.
    let text = ACACIA_FILES
        .iter()
        .find(|(n, _)| *n == "invoice_lines.json")
        .unwrap()
        .1;
    let tails: Vec<Value> = serde_json::from_str(text).unwrap();
    assert!(!tails.is_empty());
    for t in tails {
        assert!(t["invoice"].as_str().unwrap().starts_with("in_"));
        for l in t["data"].as_array().unwrap() {
            assert_eq!(l["object"], "line_item");
        }
    }
    for (file, text) in EVENT_FILES {
        let items: Vec<Value> = serde_json::from_str(text).unwrap();
        for o in items {
            assert_eq!(o["object"], "event", "{file}");
            assert!(o["id"].as_str().unwrap().starts_with("evt_"));
        }
    }
}

#[test]
fn acacia_markers() {
    let f = Fixtures::acacia();
    for s in f.resource(Resource::Subscriptions) {
        assert!(s["current_period_start"].is_i64(), "{}", s["id"]);
        assert!(s["current_period_end"].is_i64(), "{}", s["id"]);
    }
    for i in f.resource(Resource::Invoices) {
        assert!(i["charge"].is_string() || i["charge"].is_null());
        for l in i["lines"]["data"].as_array().unwrap() {
            for key in ["price", "plan", "proration", "period"] {
                assert!(l.get(key).is_some(), "{} line lacks {key}", i["id"]);
            }
        }
    }
    for c in f.resource(Resource::Charges) {
        let bt = &c["balance_transaction"];
        assert!(bt.is_string() || bt.is_null(), "an id, not an object");
    }
    let prices = f.resource(Resource::Prices);
    assert!(prices.iter().any(|p| p.get("tiers").is_some()));
    for e in f.resource(Resource::Events) {
        assert_eq!(e["api_version"], DEFAULT_API_VERSION);
    }
}

#[test]
fn every_resource_of_the_catalogue_is_present() {
    let f = Fixtures::acacia();
    for r in [
        Resource::Customers,
        Resource::Products,
        Resource::Prices,
        Resource::Subscriptions,
        Resource::SubscriptionItems,
        Resource::Invoices,
        Resource::InvoiceItems,
        Resource::Charges,
        Resource::Refunds,
        Resource::CreditNotes,
        Resource::BalanceTransactions,
        Resource::CheckoutSessions,
        Resource::Events,
    ] {
        assert!(!f.resource(r).is_empty(), "{r:?}");
    }
    // At least three customers (paging with limit 2), a canceled subscription, two refunds of one charge.
    assert!(f.resource(Resource::Customers).len() >= 3);
    assert!(
        f.resource(Resource::Subscriptions)
            .iter()
            .any(|s| s["status"] == "canceled")
    );
    let by_charge = f
        .resource(Resource::Refunds)
        .iter()
        .filter(|r| r["charge"] == "ch_DT7aFixture0003")
        .count();
    assert!(by_charge >= 2);
}

#[test]
fn one_event_per_subscribed_family() {
    let f = Fixtures::acacia();
    let types: Vec<&str> = f
        .resource(Resource::Events)
        .iter()
        .map(|e| e["type"].as_str().unwrap())
        .collect();
    type Family = (&'static str, fn(&str) -> bool);
    let families: [Family; 11] = [
        ("customer.*", |t| {
            t.starts_with("customer.") && !t.starts_with("customer.subscription.")
        }),
        ("product.*", |t| t.starts_with("product.")),
        ("price.*", |t| t.starts_with("price.")),
        ("customer.subscription.*", |t| {
            t.starts_with("customer.subscription.")
        }),
        ("invoice.*", |t| t.starts_with("invoice.")),
        ("invoiceitem.*", |t| t.starts_with("invoiceitem.")),
        ("charge.*", |t| {
            t.starts_with("charge.") && t != "charge.refund.updated"
        }),
        ("charge.refund.updated", |t| t == "charge.refund.updated"),
        ("refund.*", |t| t.starts_with("refund.")),
        ("credit_note.*", |t| t.starts_with("credit_note.")),
        ("checkout.session.completed", |t| {
            t == "checkout.session.completed"
        }),
    ];
    for (family, matches) in families {
        assert!(types.iter().any(|t| matches(t)), "no event for {family}");
    }
    // Event ids are unique.
    let mut ids: Vec<&str> = f
        .resource(Resource::Events)
        .iter()
        .map(|e| e["id"].as_str().unwrap())
        .collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), types.len());
}

#[test]
fn the_long_invoice_continues_where_its_embedded_page_stops() {
    let f = Fixtures::acacia();
    let long: Vec<&Value> = f
        .resource(Resource::Invoices)
        .iter()
        .filter(|i| i["lines"]["has_more"] == true)
        .collect();
    assert_eq!(
        long.len(),
        1,
        "exactly one invoice has more lines than a page"
    );
    let inv = long[0];
    let id = inv["id"].as_str().unwrap();
    let embedded = inv["lines"]["data"].as_array().unwrap();
    assert_eq!(embedded.len(), 10);
    let tail = f.invoice_line_tail(id);
    assert!(!tail.is_empty());
    let all = f.invoice_lines(id);
    assert_eq!(all.len(), 10 + tail.len());
    assert!(all.len() > 10);
    // No line twice; the other invoices are complete in their pages.
    let mut ids: Vec<&str> = all.iter().map(|l| l["id"].as_str().unwrap()).collect();
    let in_order = ids.clone();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), all.len());
    // Mixed order: the sequence is not sorted by id, so a sort would change it.
    assert_ne!(ids, in_order);
    // Subscription lines first, then invoice-item lines.
    let kinds: Vec<&str> = all.iter().map(|l| l["type"].as_str().unwrap()).collect();
    let first_item = kinds.iter().position(|k| *k == "invoiceitem").unwrap();
    assert!(kinds[..first_item].iter().all(|k| *k == "subscription"));
    assert!(kinds[first_item..].iter().all(|k| *k == "invoiceitem"));
    // Invoice-item lines refer to invoice items that exist, in chronological order.
    let items = f.resource(Resource::InvoiceItems);
    let dates: Vec<i64> = all[first_item..]
        .iter()
        .map(|l| {
            let ii = l["invoice_item"].as_str().unwrap();
            items.iter().find(|i| i["id"] == ii).unwrap()["date"]
                .as_i64()
                .unwrap()
        })
        .collect();
    assert!(dates.windows(2).all(|w| w[0] < w[1]), "{dates:?}");
    // The total is the sum of every line.
    let sum: i64 = all.iter().map(|l| l["amount"].as_i64().unwrap()).sum();
    assert_eq!(inv["total"].as_i64().unwrap(), sum);
    for other in f
        .resource(Resource::Invoices)
        .iter()
        .filter(|i| i["id"] != id)
    {
        assert_eq!(other["lines"]["has_more"], false);
        assert!(
            f.invoice_line_tail(other["id"].as_str().unwrap())
                .is_empty()
        );
    }
}

#[test]
fn standalone_event_fixtures_have_no_account_and_one_connect_event_has_it() {
    let mut connect = Vec::new();
    for (file, text) in EVENT_FILES {
        let events: Vec<serde_json::Value> = serde_json::from_str(text).unwrap();
        for event in events {
            match event.get("account") {
                None => {}
                Some(account) => connect.push((file, event["id"].clone(), account.clone())),
            }
        }
    }
    assert_eq!(connect.len(), 1, "{connect:?}");
    assert_eq!(connect[0].0, "connect.json");
    assert_eq!(connect[0].2, "acct_DT7aFixtureConnect01");
}
