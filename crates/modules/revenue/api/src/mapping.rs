//! The mapping contract (plan DT7c D16, D17; ADR-0075 sections 1 and 2): the Unmapped queue, the
//! manual link and the link a customer has. Names, never raw ids: a company is `{key, name}`; a
//! Stripe id is secondary detail.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::Timestamp;

/// A CRM company as a chip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CompanyChip {
    /// The key, `C-n`.
    pub key: String,
    /// The name.
    pub name: String,
}

/// A candidate for the link of a customer, waiting for a person.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct LinkSuggestion {
    /// The suggestion; `:acceptSuggestion` takes it.
    pub id: Uuid,
    /// A candidate account (`namespace:account_id`), for disagreements between automatic methods.
    pub account_ref: Option<String>,
    /// A candidate company.
    pub company: Option<CompanyChip>,
    /// `name_match` or `conflict: ...`.
    pub reason: String,
    /// 0 to 1.
    pub score: Option<f64>,
}

/// How a customer is linked now.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CustomerLink {
    /// The source key (`quince`, `toucan`).
    pub source: String,
    /// The Stripe customer id (secondary detail).
    pub customer_id: String,
    /// The product account, `namespace:account_id`.
    pub account_ref: Option<String>,
    /// `manual`, `product_trait`, `stripe_metadata` or `checkout_reference`.
    pub account_method: Option<String>,
    /// The CRM company.
    pub company: Option<CompanyChip>,
    /// `manual`, `account_company` or `crm_resolver_domain`.
    pub company_method: Option<String>,
    /// When this row became current.
    pub valid_from: Option<Timestamp>,
}

/// A customer missing an account or a company.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct UnmappedCustomer {
    /// The source key.
    pub source: String,
    /// The Stripe customer id (secondary detail).
    pub customer_id: String,
    /// The customer's name (the Stripe name, else the email's domain), when known.
    pub name: Option<String>,
    /// Current MRR in minor units.
    pub mrr_cents: i64,
    /// Currency of the MRR.
    pub currency: String,
    /// What is linked already.
    pub link: Option<CustomerLink>,
    /// Open candidates, best first.
    pub suggestions: Vec<LinkSuggestion>,
}

/// The Unmapped queue, largest MRR first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct UnmappedList {
    /// The customers.
    pub items: Vec<UnmappedCustomer>,
}

/// Sets the manual link of a customer. At least one field; a missing field stays as it is.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LinkCustomer {
    /// The product account, `namespace:account_id`.
    #[serde(default)]
    pub account_ref: Option<String>,
    /// The CRM company key, `C-n`.
    #[serde(default)]
    pub company_key: Option<String>,
}

/// Applies a suggestion as a manual link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = RevenueAcceptSuggestion)]
pub struct AcceptSuggestion {
    /// The suggestion to apply.
    pub suggestion_id: Uuid,
}

/// The customer's link after a mapping command; `link` is null when nothing is linked.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct LinkResult {
    /// The current link.
    pub link: Option<CustomerLink>,
}
