//! Typed column extraction for the raw Stripe tables (plan DT7c D8, ADR-0074 section 3).
//!
//! One function per table produces exactly the columns the SQL loaders of DT7b's synthetic seed
//! (`crates/modules/revenue/dbt/synthetic/load/*.sql`) extract, plus the provenance columns. The
//! loader parity test (`tests/revenue/parity.rs`) proves the two agree on the whole seed. The
//! extraction follows ClickHouse's `JSONExtract*` semantics: a missing, `null` or differently
//! typed field is `''` or `0`, never an error.

use serde_json::Value;

/// Why a row was fetched (`_fetch_reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchReason {
    /// The initial or re-run object backfill.
    Backfill,
    /// Fetch-on-notify after a webhook.
    Webhook,
    /// The gap-fill read of `GET /v1/events`.
    EventsPull,
    /// The nightly drift sweep.
    Drift,
    /// A replay from the archive.
    Replay,
}

impl FetchReason {
    /// The stored value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Backfill => "backfill",
            Self::Webhook => "webhook",
            Self::EventsPull => "events_pull",
            Self::Drift => "drift",
            Self::Replay => "replay",
        }
    }
}

/// The provenance columns of one fetch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provenance {
    /// `_fetched_at`: when the response arrived, in epoch milliseconds.
    pub fetched_at_ms: i64,
    /// `_fetch_reason`.
    pub reason: FetchReason,
    /// `_event_id`: the event that triggered the fetch, or `''`.
    pub event_id: String,
    /// `_api_version`: the `Stripe-Version` that was sent.
    pub api_version: String,
}

/// The raw tables, one per Stripe object type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Table {
    /// `stripe_customers`.
    Customers,
    /// `stripe_products`.
    Products,
    /// `stripe_prices`.
    Prices,
    /// `stripe_subscriptions`.
    Subscriptions,
    /// `stripe_subscription_items`.
    SubscriptionItems,
    /// `stripe_invoices`.
    Invoices,
    /// `stripe_invoice_lines`.
    InvoiceLines,
    /// `stripe_charges`.
    Charges,
    /// `stripe_refunds`.
    Refunds,
    /// `stripe_balance_transactions`.
    BalanceTransactions,
    /// `stripe_credit_notes`.
    CreditNotes,
    /// `stripe_checkout_sessions`.
    CheckoutSessions,
}

impl Table {
    /// Every raw table.
    pub const ALL: [Self; 12] = [
        Self::Customers,
        Self::Products,
        Self::Prices,
        Self::Subscriptions,
        Self::SubscriptionItems,
        Self::Invoices,
        Self::InvoiceLines,
        Self::Charges,
        Self::Refunds,
        Self::BalanceTransactions,
        Self::CreditNotes,
        Self::CheckoutSessions,
    ];

    /// The table name in `revenue_raw`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Customers => "stripe_customers",
            Self::Products => "stripe_products",
            Self::Prices => "stripe_prices",
            Self::Subscriptions => "stripe_subscriptions",
            Self::SubscriptionItems => "stripe_subscription_items",
            Self::Invoices => "stripe_invoices",
            Self::InvoiceLines => "stripe_invoice_lines",
            Self::Charges => "stripe_charges",
            Self::Refunds => "stripe_refunds",
            Self::BalanceTransactions => "stripe_balance_transactions",
            Self::CreditNotes => "stripe_credit_notes",
            Self::CheckoutSessions => "stripe_checkout_sessions",
        }
    }
}

/// A payload that is not a JSON object.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the Stripe payload is not a JSON object")]
pub struct ColumnsError;

// ---- extraction helpers (ClickHouse JSONExtract semantics) -----------------------------------

fn at<'a>(v: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut cur = v;
    for key in path {
        cur = cur.get(*key)?;
    }
    Some(cur)
}

/// `JSONExtractString`: the string at `path`, else `''`.
fn s(v: &Value, path: &[&str]) -> String {
    at(v, path)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// `JSONExtractInt`: the integer at `path`, else `0`.
fn i(v: &Value, path: &[&str]) -> i64 {
    at(v, path).and_then(Value::as_i64).unwrap_or(0)
}

/// `JSONExtractUInt`: the unsigned integer at `path`, else `0`.
fn u(v: &Value, path: &[&str]) -> u64 {
    at(v, path).and_then(Value::as_u64).unwrap_or(0)
}

/// `toUInt32(JSONExtractUInt(..))`.
fn u32_of(v: &Value, path: &[&str]) -> u32 {
    u32::try_from(u(v, path)).unwrap_or(0)
}

/// `toDateTime(JSONExtractUInt(..))`: epoch seconds as a `DateTime`.
fn ts(v: &Value, path: &[&str]) -> u32 {
    u32_of(v, path)
}

/// `toDateTime(nullIf(JSONExtractUInt(..), 0))`: `NULL` for a missing or zero timestamp.
fn ts_opt(v: &Value, path: &[&str]) -> Option<u32> {
    Some(ts(v, path)).filter(|t| *t != 0)
}

macro_rules! raw_row {
    ($(#[$doc:meta])* $name:ident { $($(#[$fdoc:meta])* $field:ident : $ty:ty),* $(,)? }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, clickhouse::Row, serde::Serialize)]
        pub struct $name {
            /// `source_id`: the Wrapt source key.
            pub source_id: String,
            /// The object id.
            pub id: String,
            $($(#[$fdoc])* #[allow(missing_docs)] pub $field: $ty,)*
            /// `1` for a tombstone (`*.deleted` event, 404 on fetch).
            pub deleted: u8,
            /// The object exactly as Stripe sent it.
            pub payload: String,
            /// `_fetched_at` (epoch ms, `DateTime64(3)`).
            #[serde(rename = "_fetched_at")]
            pub fetched_at: i64,
            /// `_fetch_reason`.
            #[serde(rename = "_fetch_reason")]
            pub fetch_reason: String,
            /// `_event_id`.
            #[serde(rename = "_event_id")]
            pub event_id: String,
            /// `_api_version`.
            #[serde(rename = "_api_version")]
            pub api_version: String,
        }
    };
}

raw_row!(
    /// A row of `stripe_customers`.
    CustomerRow { email: String, name: String, created_ts: u32 }
);
raw_row!(
    /// A row of `stripe_products`.
    ProductRow { name: String }
);
raw_row!(
    /// A row of `stripe_prices`.
    PriceRow {
        product_id: String,
        unit_amount: i64,
        currency: String,
        recurring_interval: String,
        recurring_interval_count: u32,
    }
);
raw_row!(
    /// A row of `stripe_subscriptions`.
    SubscriptionRow {
        customer_id: String,
        status: String,
        current_period_start: u32,
        current_period_end: u32,
        cancel_at: Option<u32>,
        canceled_at: Option<u32>,
        created_ts: u32,
    }
);
raw_row!(
    /// A row of `stripe_subscription_items`.
    SubscriptionItemRow { subscription_id: String, price_id: String, quantity: u32 }
);
raw_row!(
    /// A row of `stripe_invoices`.
    InvoiceRow {
        customer_id: String,
        subscription_id: String,
        status: String,
        total: i64,
        amount_paid: i64,
        amount_due: i64,
        currency: String,
        created_ts: u32,
        paid_at: Option<u32>,
    }
);
raw_row!(
    /// A row of `stripe_invoice_lines`.
    InvoiceLineRow {
        invoice_id: String,
        customer_id: String,
        subscription_id: String,
        subscription_item_id: String,
        price_id: String,
        amount: i64,
        currency: String,
        quantity: u32,
        period_start: u32,
        period_end: u32,
        line_order: u32,
    }
);
raw_row!(
    /// A row of `stripe_charges`.
    ChargeRow {
        invoice_id: String,
        customer_id: String,
        amount: i64,
        amount_refunded: i64,
        currency: String,
        status: String,
        created_ts: u32,
    }
);
raw_row!(
    /// A row of `stripe_refunds`.
    RefundRow {
        charge_id: String,
        amount: i64,
        currency: String,
        status: String,
        reason: String,
        balance_transaction_id: String,
        created_ts: u32,
    }
);
raw_row!(
    /// A row of `stripe_balance_transactions`.
    BalanceTransactionRow {
        stripe_source_id: String,
        r#type: String,
        amount: i64,
        fee: i64,
        net: i64,
        currency: String,
        created_ts: u32,
        available_on: u32,
    }
);
raw_row!(
    /// A row of `stripe_credit_notes`.
    CreditNoteRow {
        invoice_id: String,
        customer_id: String,
        status: String,
        r#type: String,
        reason: String,
        amount: i64,
        total: i64,
        currency: String,
        created_ts: u32,
    }
);
raw_row!(
    /// A row of `stripe_checkout_sessions`.
    CheckoutSessionRow {
        customer_id: String,
        client_reference_id: String,
        subscription_id: String,
        status: String,
        mode: String,
        created_ts: u32,
    }
);

/// A typed row of any raw table.
#[derive(Debug, Clone, PartialEq)]
#[allow(missing_docs)]
pub enum RawRow {
    Customer(CustomerRow),
    Product(ProductRow),
    Price(PriceRow),
    Subscription(SubscriptionRow),
    SubscriptionItem(SubscriptionItemRow),
    Invoice(InvoiceRow),
    InvoiceLine(InvoiceLineRow),
    Charge(ChargeRow),
    Refund(RefundRow),
    BalanceTransaction(BalanceTransactionRow),
    CreditNote(CreditNoteRow),
    CheckoutSession(CheckoutSessionRow),
}

macro_rules! each_row {
    ($self:expr, $r:ident => $body:expr) => {
        match $self {
            RawRow::Customer($r) => $body,
            RawRow::Product($r) => $body,
            RawRow::Price($r) => $body,
            RawRow::Subscription($r) => $body,
            RawRow::SubscriptionItem($r) => $body,
            RawRow::Invoice($r) => $body,
            RawRow::InvoiceLine($r) => $body,
            RawRow::Charge($r) => $body,
            RawRow::Refund($r) => $body,
            RawRow::BalanceTransaction($r) => $body,
            RawRow::CreditNote($r) => $body,
            RawRow::CheckoutSession($r) => $body,
        }
    };
}

impl RawRow {
    /// The table the row belongs to.
    #[must_use]
    pub const fn table(&self) -> Table {
        match self {
            Self::Customer(_) => Table::Customers,
            Self::Product(_) => Table::Products,
            Self::Price(_) => Table::Prices,
            Self::Subscription(_) => Table::Subscriptions,
            Self::SubscriptionItem(_) => Table::SubscriptionItems,
            Self::Invoice(_) => Table::Invoices,
            Self::InvoiceLine(_) => Table::InvoiceLines,
            Self::Charge(_) => Table::Charges,
            Self::Refund(_) => Table::Refunds,
            Self::BalanceTransaction(_) => Table::BalanceTransactions,
            Self::CreditNote(_) => Table::CreditNotes,
            Self::CheckoutSession(_) => Table::CheckoutSessions,
        }
    }

    /// The object id.
    #[must_use]
    pub fn id(&self) -> &str {
        each_row!(self, r => &r.id)
    }

    /// `_fetched_at` in epoch milliseconds.
    #[must_use]
    pub fn fetched_at_ms(&self) -> i64 {
        each_row!(self, r => r.fetched_at)
    }

    /// The Stripe customer the row belongs to: the object's own id for a customer, the typed
    /// `customer_id` column for the tables that have one, `None` for the others.
    #[must_use]
    pub fn customer_id(&self) -> Option<&str> {
        let id = match self {
            Self::Customer(r) => &r.id,
            Self::Subscription(r) => &r.customer_id,
            Self::Invoice(r) => &r.customer_id,
            Self::InvoiceLine(r) => &r.customer_id,
            Self::Charge(r) => &r.customer_id,
            Self::CreditNote(r) => &r.customer_id,
            Self::CheckoutSession(r) => &r.customer_id,
            _ => return None,
        };
        Some(id.as_str()).filter(|c| !c.is_empty())
    }

    /// `_fetch_reason`.
    #[must_use]
    pub fn fetch_reason(&self) -> &str {
        each_row!(self, r => &r.fetch_reason)
    }

    /// The payload text.
    #[must_use]
    pub fn payload(&self) -> &str {
        each_row!(self, r => &r.payload)
    }

    /// Marks the row a tombstone.
    pub fn set_deleted(&mut self) {
        each_row!(self, r => r.deleted = 1);
    }

    /// Whether the row is a tombstone.
    #[must_use]
    pub fn is_deleted(&self) -> bool {
        each_row!(self, r => r.deleted != 0)
    }

    /// `_event_id`.
    #[must_use]
    pub fn event_id(&self) -> &str {
        each_row!(self, r => &r.event_id)
    }

    /// `_api_version`.
    #[must_use]
    pub fn api_version(&self) -> &str {
        each_row!(self, r => &r.api_version)
    }

    /// The invoice and 1-based position of an invoice line (the line object has neither), `None`
    /// for any other row.
    #[must_use]
    pub fn line_position(&self) -> Option<(&str, u32)> {
        match self {
            Self::InvoiceLine(r) => Some((r.invoice_id.as_str(), r.line_order)),
            _ => None,
        }
    }

    /// Replaces the payload and, for a customer, the typed columns read from it (`email`,
    /// `name`), so a rewritten payload and its row never disagree.
    pub fn replace_payload(&mut self, payload: String) {
        if let Self::Customer(r) = self
            && let Ok(v) = serde_json::from_str::<Value>(&payload)
        {
            r.email = s(&v, &["email"]);
            r.name = s(&v, &["name"]);
        }
        each_row!(self, r => r.payload = payload);
    }
}

/// Everything the columns share: the source, the payload and its provenance.
struct Common<'a> {
    source: &'a str,
    payload: &'a str,
    prov: &'a Provenance,
    deleted: bool,
}

impl Common<'_> {
    fn parse(&self) -> Result<Value, ColumnsError> {
        let v: Value = serde_json::from_str(self.payload).map_err(|_| ColumnsError)?;
        if v.is_object() {
            Ok(v)
        } else {
            Err(ColumnsError)
        }
    }
}

macro_rules! build {
    ($c:expr, $v:expr, $row:ident { $($field:ident : $value:expr),* $(,)? }) => {
        $row {
            source_id: $c.source.to_owned(),
            id: s($v, &["id"]),
            $($field: $value,)*
            deleted: u8::from($c.deleted),
            payload: $c.payload.to_owned(),
            fetched_at: $c.prov.fetched_at_ms,
            fetch_reason: $c.prov.reason.as_str().to_owned(),
            event_id: $c.prov.event_id.clone(),
            api_version: $c.prov.api_version.clone(),
        }
    };
}

/// Extracts the row of `table` from one Stripe object. `payload` is the object exactly as Stripe
/// sent it (a tombstone: the event's `data.object`). Invoice lines have their own constructor,
/// [`invoice_line`], because their invoice, customer and order are not in the line object.
///
/// # Errors
/// [`ColumnsError`] when `payload` is not a JSON object, or `table` is `InvoiceLines`.
pub fn extract(
    table: Table,
    source: &str,
    payload: &str,
    prov: &Provenance,
    deleted: bool,
) -> Result<RawRow, ColumnsError> {
    let c = Common {
        source,
        payload,
        prov,
        deleted,
    };
    let v = &c.parse()?;
    Ok(match table {
        Table::Customers => RawRow::Customer(build!(
            c,
            v,
            CustomerRow {
                email: s(v, &["email"]),
                name: s(v, &["name"]),
                created_ts: ts(v, &["created"]),
            }
        )),
        Table::Products => RawRow::Product(build!(
            c,
            v,
            ProductRow {
                name: s(v, &["name"])
            }
        )),
        Table::Prices => RawRow::Price(build!(
            c,
            v,
            PriceRow {
                product_id: s(v, &["product"]),
                unit_amount: i(v, &["unit_amount"]),
                currency: s(v, &["currency"]),
                recurring_interval: s(v, &["recurring", "interval"]),
                recurring_interval_count: u32_of(v, &["recurring", "interval_count"]),
            }
        )),
        Table::Subscriptions => RawRow::Subscription(build!(
            c,
            v,
            SubscriptionRow {
                customer_id: s(v, &["customer"]),
                status: s(v, &["status"]),
                current_period_start: ts(v, &["current_period_start"]),
                current_period_end: ts(v, &["current_period_end"]),
                cancel_at: ts_opt(v, &["cancel_at"]),
                canceled_at: ts_opt(v, &["canceled_at"]),
                created_ts: ts(v, &["created"]),
            }
        )),
        Table::SubscriptionItems => RawRow::SubscriptionItem(build!(
            c,
            v,
            SubscriptionItemRow {
                subscription_id: s(v, &["subscription"]),
                price_id: s(v, &["price", "id"]),
                quantity: u32_of(v, &["quantity"]),
            }
        )),
        Table::Invoices => RawRow::Invoice(build!(
            c,
            v,
            InvoiceRow {
                customer_id: s(v, &["customer"]),
                subscription_id: s(v, &["subscription"]),
                status: s(v, &["status"]),
                total: i(v, &["total"]),
                amount_paid: i(v, &["amount_paid"]),
                amount_due: i(v, &["amount_due"]),
                currency: s(v, &["currency"]),
                created_ts: ts(v, &["created"]),
                paid_at: ts_opt(v, &["status_transitions", "paid_at"]),
            }
        )),
        Table::InvoiceLines => return Err(ColumnsError),
        Table::Charges => RawRow::Charge(build!(
            c,
            v,
            ChargeRow {
                invoice_id: s(v, &["invoice"]),
                customer_id: s(v, &["customer"]),
                amount: i(v, &["amount"]),
                amount_refunded: i(v, &["amount_refunded"]),
                currency: s(v, &["currency"]),
                status: s(v, &["status"]),
                created_ts: ts(v, &["created"]),
            }
        )),
        Table::Refunds => RawRow::Refund(build!(
            c,
            v,
            RefundRow {
                charge_id: s(v, &["charge"]),
                amount: i(v, &["amount"]),
                currency: s(v, &["currency"]),
                status: s(v, &["status"]),
                reason: s(v, &["reason"]),
                balance_transaction_id: s(v, &["balance_transaction"]),
                created_ts: ts(v, &["created"]),
            }
        )),
        Table::BalanceTransactions => RawRow::BalanceTransaction(build!(
            c,
            v,
            BalanceTransactionRow {
                stripe_source_id: s(v, &["source"]),
                r#type: s(v, &["type"]),
                amount: i(v, &["amount"]),
                fee: i(v, &["fee"]),
                net: i(v, &["net"]),
                currency: s(v, &["currency"]),
                created_ts: ts(v, &["created"]),
                available_on: ts(v, &["available_on"]),
            }
        )),
        Table::CreditNotes => RawRow::CreditNote(build!(
            c,
            v,
            CreditNoteRow {
                invoice_id: s(v, &["invoice"]),
                customer_id: s(v, &["customer"]),
                status: s(v, &["status"]),
                r#type: s(v, &["type"]),
                reason: s(v, &["reason"]),
                amount: i(v, &["amount"]),
                total: i(v, &["total"]),
                currency: s(v, &["currency"]),
                created_ts: ts(v, &["created"]),
            }
        )),
        Table::CheckoutSessions => RawRow::CheckoutSession(build!(
            c,
            v,
            CheckoutSessionRow {
                customer_id: s(v, &["customer"]),
                client_reference_id: s(v, &["client_reference_id"]),
                subscription_id: s(v, &["subscription"]),
                status: s(v, &["status"]),
                mode: s(v, &["mode"]),
                created_ts: ts(v, &["created"]),
            }
        )),
    })
}

/// The row of one invoice line. `invoice_id` and `customer_id` come from the invoice the line
/// belongs to and `order` is the line's 1-based position in the invoice's sequence (the
/// line object has neither).
///
/// # Errors
/// [`ColumnsError`] when `payload` is not a JSON object.
pub fn invoice_line(
    source: &str,
    payload: &str,
    invoice_id: &str,
    customer_id: &str,
    order: u32,
    prov: &Provenance,
) -> Result<RawRow, ColumnsError> {
    let c = Common {
        source,
        payload,
        prov,
        deleted: false,
    };
    let v = &c.parse()?;
    Ok(RawRow::InvoiceLine(build!(
        c,
        v,
        InvoiceLineRow {
            invoice_id: invoice_id.to_owned(),
            customer_id: customer_id.to_owned(),
            subscription_id: s(v, &["subscription"]),
            subscription_item_id: s(v, &["subscription_item"]),
            price_id: s(v, &["price", "id"]),
            amount: i(v, &["amount"]),
            currency: s(v, &["currency"]),
            quantity: u32_of(v, &["quantity"]),
            period_start: ts(v, &["period", "start"]),
            period_end: ts(v, &["period", "end"]),
            line_order: order,
        }
    )))
}
