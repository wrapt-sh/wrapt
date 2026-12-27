//! The catalogue of Stripe resources Revenue reads (DT7a D4): each one's list path, retrieve
//! path and default parameters, and the helpers on [`StripeClient`] that use them.
//!
//! Invoice lines are not a [`Resource`]: they need an invoice (see
//! [`StripeClient::invoice_lines`]). Events have their own helper,
//! [`StripeClient::list_events`], for the `types[]` rules.

use serde::Deserialize;
use serde_json::value::RawValue;

use crate::client::StripeClient;
use crate::error::StripeError;
use crate::pagination::{ListParams, ListedPage, Pages, refused};
use crate::raw::{Fetched, RawObject};

/// The most event types one `list_events` call filters on (Stripe's limit).
pub const MAX_EVENT_TYPES: usize = 20;

/// A Stripe resource with a top-level list and retrieve endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Resource {
    Customers,
    Products,
    Prices,
    Subscriptions,
    SubscriptionItems,
    Invoices,
    InvoiceItems,
    Charges,
    Refunds,
    CreditNotes,
    BalanceTransactions,
    CheckoutSessions,
    Events,
}

impl Resource {
    /// The list endpoint.
    #[must_use]
    pub fn list_path(self) -> &'static str {
        match self {
            Self::Customers => "/v1/customers",
            Self::Products => "/v1/products",
            Self::Prices => "/v1/prices",
            Self::Subscriptions => "/v1/subscriptions",
            Self::SubscriptionItems => "/v1/subscription_items",
            Self::Invoices => "/v1/invoices",
            Self::InvoiceItems => "/v1/invoiceitems",
            Self::Charges => "/v1/charges",
            Self::Refunds => "/v1/refunds",
            Self::CreditNotes => "/v1/credit_notes",
            Self::BalanceTransactions => "/v1/balance_transactions",
            Self::CheckoutSessions => "/v1/checkout/sessions",
            Self::Events => "/v1/events",
        }
    }

    /// The retrieve endpoint of `id`, percent-encoded as one path segment.
    ///
    /// # Errors
    /// [`StripeError::InvalidRequest`] (`invalid_id`) for an empty id or `.` / `..`.
    pub fn retrieve_path(self, id: &str) -> Result<String, StripeError> {
        Ok(format!("{}/{}", self.list_path(), segment(id)?))
    }

    /// Parameters every list of this resource sends unless the caller gave the same key.
    fn list_defaults(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::Prices => &[("expand[]", "data.tiers")],
            Self::Subscriptions => &[("status", "all")],
            Self::Charges => &[("expand[]", "data.balance_transaction")],
            _ => &[],
        }
    }

    /// The `expand[]` names a retrieve of this resource sends.
    pub(crate) fn retrieve_expand(self) -> &'static [&'static str] {
        match self {
            Self::Prices => &["tiers"],
            Self::Charges => &["balance_transaction"],
            _ => &[],
        }
    }
}

/// `id` as one path segment: everything but unreserved ASCII is percent-encoded, so an id with
/// `/`, `?` or `#` cannot change the path.
fn segment(id: &str) -> Result<String, StripeError> {
    if id.is_empty() || id == "." || id == ".." {
        return Err(StripeError::invalid_local("invalid_id"));
    }
    let mut out = String::with_capacity(id.len());
    for b in id.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    Ok(out)
}

/// `params` with the resource's default parameters (a default is not added when `params.extra`
/// has the same key, except `expand[]`, which accumulates).
fn resource_params(resource: Resource, mut params: ListParams) -> Result<ListParams, StripeError> {
    for (k, v) in resource.list_defaults() {
        let given = params.extra.iter().any(|(key, _)| key == k);
        if *k == "expand[]" || !given {
            params.extra.push(((*k).to_owned(), (*v).to_owned()));
        }
    }
    if resource == Resource::SubscriptionItems
        && !params
            .extra
            .iter()
            .any(|(k, v)| k == "subscription" && !v.is_empty())
    {
        return Err(StripeError::invalid_local("subscription_required"));
    }
    Ok(params)
}

#[derive(Deserialize)]
struct EmbeddedLines {
    data: Vec<Box<RawValue>>,
    has_more: bool,
}

#[derive(Deserialize)]
struct WithLines {
    lines: EmbeddedLines,
}

impl StripeClient {
    /// Lists `resource` with its default parameters (table D4) and `params`. A default is not
    /// sent when `params.extra` has the same key (except `expand[]`, which accumulates).
    /// [`Resource::SubscriptionItems`] needs a `subscription` in `params.extra`; use
    /// [`list_subscription_items`](Self::list_subscription_items).
    pub fn list_resource(&self, resource: Resource, params: ListParams) -> Pages<'_> {
        match resource_params(resource, params) {
            Ok(params) => self.list(resource.list_path(), params),
            Err(e) => refused(e),
        }
    }

    /// One page of `resource` (default parameters as [`list_resource`](Self::list_resource)).
    ///
    /// # Errors
    /// As [`list_page`](Self::list_page), and `subscription_required` for subscription items
    /// without a subscription.
    pub async fn list_resource_page(
        &self,
        resource: Resource,
        params: ListParams,
    ) -> Result<ListedPage, StripeError> {
        let params = resource_params(resource, params)?;
        self.list_page(resource.list_path(), params).await
    }

    /// One page of the lines of `invoice_id` from `/v1/invoices/{id}/lines`, after
    /// `starting_after`.
    ///
    /// # Errors
    /// As [`list_page`](Self::list_page), and `invalid_id` for an unusable id.
    pub async fn invoice_lines_page(
        &self,
        invoice_id: &str,
        starting_after: Option<&str>,
    ) -> Result<ListedPage, StripeError> {
        let path = format!("/v1/invoices/{}/lines", segment(invoice_id)?);
        let params = ListParams {
            starting_after: starting_after.map(str::to_owned),
            ..ListParams::default()
        };
        self.list_page(&path, params).await
    }

    /// Fetches one object of `resource` with its default expansions; `None` on 404.
    ///
    /// # Errors
    /// As [`retrieve`](Self::retrieve), and `invalid_id` for an unusable id.
    pub async fn retrieve_resource(
        &self,
        resource: Resource,
        id: &str,
    ) -> Result<Option<Fetched<RawObject>>, StripeError> {
        let path = resource.retrieve_path(id)?;
        self.retrieve(&path, resource.retrieve_expand()).await
    }

    /// The items of subscription `subscription_id`.
    pub fn list_subscription_items(
        &self,
        subscription_id: &str,
        mut params: ListParams,
    ) -> Pages<'_> {
        if subscription_id.is_empty() {
            return refused(StripeError::invalid_local("subscription_required"));
        }
        params
            .extra
            .push(("subscription".to_owned(), subscription_id.to_owned()));
        self.list_resource(Resource::SubscriptionItems, params)
    }

    /// Refunds, of one charge when `charge` is given.
    pub fn list_refunds(&self, charge: Option<&str>, mut params: ListParams) -> Pages<'_> {
        if let Some(c) = charge {
            params.extra.push(("charge".to_owned(), c.to_owned()));
        }
        self.list_resource(Resource::Refunds, params)
    }

    /// Every line of `invoice`: its embedded `lines.data` first, then, only when `lines.has_more`,
    /// the rest from `/v1/invoices/{id}/lines` after the last embedded line (ADR-0074 section 4);
    /// when the embedded page is empty but `has_more` is true, from the first page, without
    /// `starting_after`. No request is made when `has_more` is false. The embedded lines inherit
    /// the invoice's `fetched_at`, `api_version` and `request_id` (they arrived in that
    /// response); continuation lines carry their own page's.
    ///
    /// An invoice without an `id` or without a `lines` list is a local `BadResponse`.
    pub fn invoice_lines(&self, invoice: &Fetched<RawObject>) -> Pages<'_> {
        let bad = || refused(StripeError::BadResponse("an invoice with lines"));
        let Some(id) = invoice.value.id() else {
            return bad();
        };
        let Ok(path) = segment(id).map(|s| format!("/v1/invoices/{s}/lines")) else {
            return bad();
        };
        let Ok(WithLines { lines }) = serde_json::from_str::<WithLines>(invoice.value.get()) else {
            return bad();
        };
        let mut items = Vec::with_capacity(lines.data.len());
        for raw in &lines.data {
            match RawObject::from_raw_value(raw) {
                Ok(o) => items.push(invoice.clone().map(|_| o)),
                Err(e) => return refused(e),
            }
        }
        let cursor = items.last().and_then(|f| f.value.id()).map(str::to_owned);
        let query = match ListParams::default().query() {
            Ok(q) => q,
            Err(e) => return refused(e),
        };
        self.pages(path, query, items, cursor, lines.has_more)
    }

    /// Events, optionally from `created_gte`, of one to 20 `types` (`types[]` once per type).
    /// No request is sent for 0 or more than 20 types.
    pub fn list_events(&self, created_gte: Option<i64>, types: &[&str]) -> Pages<'_> {
        if types.is_empty() || types.len() > MAX_EVENT_TYPES {
            return refused(StripeError::invalid_local(if types.is_empty() {
                "no_event_types"
            } else {
                "too_many_types"
            }));
        }
        let params = ListParams {
            created_gte,
            extra: types
                .iter()
                .map(|t| ("types[]".to_owned(), (*t).to_owned()))
                .collect(),
            ..ListParams::default()
        };
        self.list_resource(Resource::Events, params)
    }
}
