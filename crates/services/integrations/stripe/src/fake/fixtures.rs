//! The fictional fixtures in the `2024-11-20.acacia` shape (DT7a D13), compiled into the crate
//! with `include_str!` so other crates (DT7c) use them without file paths.
//!
//! One JSON array per resource under `fixtures/acacia/`, one file per event family under
//! `fixtures/events/`. `invoice_lines.json` is the exception in shape: an array of
//! `{ "invoice": <id>, "data": [<line>, ...] }`, the lines of an invoice that do not fit the
//! invoice's embedded page of ten (Stripe serves them only from `/v1/invoices/{id}/lines`).

use std::collections::BTreeMap;

use serde_json::Value;

use crate::resources::Resource;

/// The resource files: `(file name, text)`.
pub const ACACIA_FILES: [(&str, &str); 13] = [
    (
        "customers.json",
        include_str!("../../fixtures/acacia/customers.json"),
    ),
    (
        "products.json",
        include_str!("../../fixtures/acacia/products.json"),
    ),
    (
        "prices.json",
        include_str!("../../fixtures/acacia/prices.json"),
    ),
    (
        "subscriptions.json",
        include_str!("../../fixtures/acacia/subscriptions.json"),
    ),
    (
        "subscription_items.json",
        include_str!("../../fixtures/acacia/subscription_items.json"),
    ),
    (
        "invoices.json",
        include_str!("../../fixtures/acacia/invoices.json"),
    ),
    (
        "invoice_lines.json",
        include_str!("../../fixtures/acacia/invoice_lines.json"),
    ),
    (
        "invoiceitems.json",
        include_str!("../../fixtures/acacia/invoiceitems.json"),
    ),
    (
        "charges.json",
        include_str!("../../fixtures/acacia/charges.json"),
    ),
    (
        "refunds.json",
        include_str!("../../fixtures/acacia/refunds.json"),
    ),
    (
        "credit_notes.json",
        include_str!("../../fixtures/acacia/credit_notes.json"),
    ),
    (
        "balance_transactions.json",
        include_str!("../../fixtures/acacia/balance_transactions.json"),
    ),
    (
        "checkout_sessions.json",
        include_str!("../../fixtures/acacia/checkout_sessions.json"),
    ),
];

/// The event files, one per family: `(file name, text)`.
pub const EVENT_FILES: [(&str, &str); 11] = [
    (
        "customer.json",
        include_str!("../../fixtures/events/customer.json"),
    ),
    (
        "product.json",
        include_str!("../../fixtures/events/product.json"),
    ),
    (
        "price.json",
        include_str!("../../fixtures/events/price.json"),
    ),
    (
        "subscription.json",
        include_str!("../../fixtures/events/subscription.json"),
    ),
    (
        "invoice.json",
        include_str!("../../fixtures/events/invoice.json"),
    ),
    (
        "invoiceitem.json",
        include_str!("../../fixtures/events/invoiceitem.json"),
    ),
    (
        "charge.json",
        include_str!("../../fixtures/events/charge.json"),
    ),
    (
        "refund.json",
        include_str!("../../fixtures/events/refund.json"),
    ),
    (
        "credit_note.json",
        include_str!("../../fixtures/events/credit_note.json"),
    ),
    (
        "checkout_session.json",
        include_str!("../../fixtures/events/checkout_session.json"),
    ),
    // The one Connect event (an event on a connected account); every other event is standalone
    // and has no `account`.
    (
        "connect.json",
        include_str!("../../fixtures/events/connect.json"),
    ),
];

/// The parsed fixtures.
#[derive(Debug, Clone)]
pub struct Fixtures {
    resources: Vec<(Resource, Vec<Value>)>,
    tails: BTreeMap<String, Vec<Value>>,
}

impl Fixtures {
    /// The fixtures at `2024-11-20.acacia`.
    ///
    /// # Panics
    /// If a compiled-in file is not the JSON it must be (a test of this crate catches that).
    #[must_use]
    pub fn acacia() -> Self {
        let file = |name: &str| -> &'static str {
            ACACIA_FILES
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, t)| *t)
                .unwrap_or("[]")
        };
        let array = |text: &str| -> Vec<Value> {
            match serde_json::from_str::<Value>(text) {
                Ok(Value::Array(items)) => items,
                _ => panic!("a fixture file is not a JSON array"),
            }
        };
        let mut events = Vec::new();
        for (_, text) in EVENT_FILES {
            events.extend(array(text));
        }
        let mut tails = BTreeMap::new();
        for entry in array(file("invoice_lines.json")) {
            let id = entry["invoice"].as_str().unwrap_or_default().to_owned();
            tails.insert(id, entry["data"].as_array().cloned().unwrap_or_default());
        }
        let resources = vec![
            (Resource::Customers, array(file("customers.json"))),
            (Resource::Products, array(file("products.json"))),
            (Resource::Prices, array(file("prices.json"))),
            (Resource::Subscriptions, array(file("subscriptions.json"))),
            (
                Resource::SubscriptionItems,
                array(file("subscription_items.json")),
            ),
            (Resource::Invoices, array(file("invoices.json"))),
            (Resource::InvoiceItems, array(file("invoiceitems.json"))),
            (Resource::Charges, array(file("charges.json"))),
            (Resource::Refunds, array(file("refunds.json"))),
            (Resource::CreditNotes, array(file("credit_notes.json"))),
            (
                Resource::BalanceTransactions,
                array(file("balance_transactions.json")),
            ),
            (
                Resource::CheckoutSessions,
                array(file("checkout_sessions.json")),
            ),
            (Resource::Events, events),
        ];
        Self { resources, tails }
    }

    /// The objects of `resource`, in file order.
    #[must_use]
    pub fn resource(&self, resource: Resource) -> &[Value] {
        self.resources
            .iter()
            .find(|(r, _)| *r == resource)
            .map_or(&[], |(_, v)| v.as_slice())
    }

    /// The lines of invoice `invoice_id` that are not in its embedded page, in order.
    #[must_use]
    pub fn invoice_line_tail(&self, invoice_id: &str) -> &[Value] {
        self.tails.get(invoice_id).map_or(&[], Vec::as_slice)
    }

    /// The whole line sequence of invoice `invoice_id` as written in the fixtures: the embedded
    /// page, then the tail. The fake serves slices of exactly this.
    #[must_use]
    pub fn invoice_lines(&self, invoice_id: &str) -> Vec<Value> {
        let mut out: Vec<Value> = self
            .resource(Resource::Invoices)
            .iter()
            .find(|i| i["id"] == invoice_id)
            .and_then(|i| i["lines"]["data"].as_array().cloned())
            .unwrap_or_default();
        out.extend(self.invoice_line_tail(invoice_id).iter().cloned());
        out
    }

    /// The invoice ids that have a line tail.
    pub fn invoices_with_tail(&self) -> impl Iterator<Item = &str> {
        self.tails.keys().map(String::as_str)
    }
}
