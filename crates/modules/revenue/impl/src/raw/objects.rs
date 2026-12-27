//! From one fetched Stripe object to its raw rows (plan DT7c D6, D8): the object's own row and the
//! rows of what it embeds (an invoice's lines, a subscription's items). A list embedded in an
//! object may have more entries than Stripe sent; the caller continues it with
//! [`StripeApi::invoice_lines_page`](wrapt_integrations_api::StripeApi::invoice_lines_page) or
//! `subscription_items_page` and turns those pages into rows with [`invoice_line_rows`] and
//! [`subscription_item_rows`].

use serde::Deserialize;
use serde_json::value::RawValue;
use wrapt_integrations_api::stripe::{StripeObjectKind, StripeRaw};

use super::columns::{ColumnsError, FetchReason, Provenance, RawRow, Table, extract, invoice_line};

/// A list embedded in an object that Stripe did not send in full.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum More {
    /// The invoice's lines continue after `after`; the next line has order `next_order`.
    InvoiceLines {
        /// The invoice.
        invoice_id: String,
        /// Its customer.
        customer_id: String,
        /// The id of the last line received.
        after: String,
        /// The 1-based order of the next line.
        next_order: u32,
    },
    /// The subscription's items continue after `after`.
    SubscriptionItems {
        /// The subscription.
        subscription_id: String,
        /// The id of the last item received.
        after: String,
    },
}

/// The rows of one object and the continuation of what it embeds.
#[derive(Debug, Clone, PartialEq)]
pub struct Expanded {
    /// The object's row, then the rows of what it embeds.
    pub rows: Vec<RawRow>,
    /// The embedded list that has more.
    pub more: Option<More>,
}

#[derive(Deserialize)]
struct Embedded<'a> {
    #[serde(borrow)]
    lines: Option<List<'a>>,
    #[serde(borrow)]
    items: Option<List<'a>>,
}

#[derive(Deserialize)]
struct List<'a> {
    #[serde(borrow, default)]
    data: Vec<&'a RawValue>,
    #[serde(default)]
    has_more: bool,
}

/// The provenance of a response: its arrival time and API version, and why it was fetched.
#[must_use]
pub fn provenance(raw: &StripeRaw, reason: FetchReason, event_id: &str) -> Provenance {
    Provenance {
        fetched_at_ms: raw.fetched_at.as_jiff().as_millisecond(),
        reason,
        event_id: event_id.to_owned(),
        api_version: raw.api_version.clone(),
    }
}

/// The table a Stripe kind is stored in, or `None` for kinds that are not stored on their own
/// (invoice items are only used to find their invoice; events are archived, not tabled).
#[must_use]
pub const fn table_of(kind: StripeObjectKind) -> Option<Table> {
    Some(match kind {
        StripeObjectKind::Customer => Table::Customers,
        StripeObjectKind::Product => Table::Products,
        StripeObjectKind::Price => Table::Prices,
        StripeObjectKind::Subscription => Table::Subscriptions,
        StripeObjectKind::SubscriptionItem => Table::SubscriptionItems,
        StripeObjectKind::Invoice => Table::Invoices,
        StripeObjectKind::Charge => Table::Charges,
        StripeObjectKind::Refund => Table::Refunds,
        StripeObjectKind::CreditNote => Table::CreditNotes,
        StripeObjectKind::BalanceTransaction => Table::BalanceTransactions,
        StripeObjectKind::CheckoutSession => Table::CheckoutSessions,
        StripeObjectKind::InvoiceItem | StripeObjectKind::Event => return None,
    })
}

fn text(raw: &StripeRaw) -> Result<&str, ColumnsError> {
    std::str::from_utf8(&raw.bytes).map_err(|_| ColumnsError)
}

/// The rows of one fetched object: its own and those of its embedded invoice lines or
/// subscription items.
///
/// # Errors
/// [`ColumnsError`] for a kind that has no table or a payload that is not a JSON object.
pub fn rows_for(
    kind: StripeObjectKind,
    source: &str,
    raw: &StripeRaw,
    prov: &Provenance,
) -> Result<Expanded, ColumnsError> {
    let table = table_of(kind).ok_or(ColumnsError)?;
    let payload = text(raw)?;
    let own = extract(table, source, payload, prov, false)?;
    let mut rows = vec![own];
    let mut more = None;
    if matches!(
        kind,
        StripeObjectKind::Invoice | StripeObjectKind::Subscription
    ) {
        let embedded: Embedded<'_> = serde_json::from_str(payload).map_err(|_| ColumnsError)?;
        match kind {
            StripeObjectKind::Invoice => {
                if let Some(lines) = embedded.lines {
                    let customer = rows[0].customer_id().unwrap_or_default().to_owned();
                    let pairs: Vec<&str> = lines.data.iter().map(|r| r.get()).collect();
                    let (line_rows, last) =
                        invoice_line_rows(source, &raw.id, &customer, 1, &pairs, prov)?;
                    let next_order = u32::try_from(line_rows.len()).unwrap_or(u32::MAX) + 1;
                    if lines.has_more
                        && let Some(after) = last
                    {
                        more = Some(More::InvoiceLines {
                            invoice_id: raw.id.clone(),
                            customer_id: customer,
                            after,
                            next_order,
                        });
                    }
                    rows.extend(line_rows);
                }
            }
            _ => {
                if let Some(items) = embedded.items {
                    let texts: Vec<&str> = items.data.iter().map(|r| r.get()).collect();
                    let (item_rows, last) = subscription_item_rows(source, &texts, prov)?;
                    if items.has_more
                        && let Some(after) = last
                    {
                        more = Some(More::SubscriptionItems {
                            subscription_id: raw.id.clone(),
                            after,
                        });
                    }
                    rows.extend(item_rows);
                }
            }
        }
    }
    Ok(Expanded { rows, more })
}

/// The row of a charge's expanded balance transaction (`expand[]=balance_transaction`), when the
/// payload carries the object and not just its id.
///
/// # Errors
/// [`ColumnsError`] when the payload is not JSON or the embedded object is malformed.
pub fn expanded_balance_transaction(
    source: &str,
    charge_payload: &str,
    prov: &Provenance,
) -> Result<Option<RawRow>, ColumnsError> {
    #[derive(Deserialize)]
    struct Charge<'a> {
        #[serde(borrow)]
        balance_transaction: Option<&'a RawValue>,
    }
    let charge: Charge<'_> = serde_json::from_str(charge_payload).map_err(|_| ColumnsError)?;
    let Some(bt) = charge.balance_transaction.map(RawValue::get) else {
        return Ok(None);
    };
    if !bt.starts_with('{') {
        return Ok(None);
    }
    extract(Table::BalanceTransactions, source, bt, prov, false).map(Some)
}

fn last_id(payload: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Id {
        id: Option<String>,
    }
    serde_json::from_str::<Id>(payload).ok()?.id
}

/// The rows of invoice lines given as their exact JSON texts, in order, starting at the 1-based
/// `first_order`, and the id of the last line.
///
/// # Errors
/// [`ColumnsError`] for a line that is not a JSON object.
pub fn invoice_line_rows(
    source: &str,
    invoice_id: &str,
    customer_id: &str,
    first_order: u32,
    lines: &[&str],
    prov: &Provenance,
) -> Result<(Vec<RawRow>, Option<String>), ColumnsError> {
    let mut rows = Vec::with_capacity(lines.len());
    for (offset, line) in lines.iter().enumerate() {
        let order = first_order + u32::try_from(offset).unwrap_or(0);
        rows.push(invoice_line(
            source,
            line,
            invoice_id,
            customer_id,
            order,
            prov,
        )?);
    }
    let last = lines.last().and_then(|l| last_id(l));
    Ok((rows, last))
}

/// The rows of subscription items given as their exact JSON texts, and the id of the last item.
///
/// # Errors
/// [`ColumnsError`] for an item that is not a JSON object.
pub fn subscription_item_rows(
    source: &str,
    items: &[&str],
    prov: &Provenance,
) -> Result<(Vec<RawRow>, Option<String>), ColumnsError> {
    let mut rows = Vec::with_capacity(items.len());
    for item in items {
        rows.push(extract(
            Table::SubscriptionItems,
            source,
            item,
            prov,
            false,
        )?);
    }
    let last = items.last().and_then(|i| last_id(i));
    Ok((rows, last))
}
