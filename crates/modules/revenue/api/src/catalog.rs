//! The price catalog read (ADR-0111, CP0): the project's Stripe products and prices, served so
//! that CRM pricing never types a price.
//!
//! Authorization: `revenue:read` only. The catalog holds list prices, not revenue figures, so it
//! does NOT need `dc:revenue` (2026-11-12).

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;
use wrapt_core::Ctx;

use crate::RevenueError;

/// Filters of a catalog price list. Unknown JSON fields are ignored so a field (a `project`) can
/// be added later without a breaking change; build values with `..Default::default()`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(default)]
pub struct CatalogQuery {
    /// The project (slug or id; ADR-0112) whose sources are read. Omitted: every source the
    /// caller reaches; while project isolation is off nothing changes.
    pub project: Option<String>,
    /// A source key. Omitted: the only source of the project (`409 source_ambiguous` with
    /// several, `409 no_source` with none).
    pub source: Option<String>,
    /// ISO currency the prices are read in (lower case), after `currency_options`.
    pub currency: Option<String>,
    /// Only the prices of this Stripe product id.
    pub product: Option<String>,
    /// Also return prices that are not offered, with the reason in `not_offered`.
    pub include_inactive: bool,
    /// Also return one-time prices.
    pub include_one_time: bool,
    /// Text filter over the product name, nickname and lookup key.
    pub q: Option<String>,
    /// Page size.
    pub limit: Option<u32>,
    /// Opaque cursor from the previous page's `next_cursor`.
    pub cursor: Option<String>,
}

/// Why a price cannot be offered on a deal (the first failing rule).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NotOffered {
    /// The price is archived in Stripe.
    Archived,
    /// The product is archived in Stripe.
    ProductArchived,
    /// A metered price has no quantity to estimate.
    Metered,
    /// The customer chooses the amount.
    CustomAmount,
    /// The price lists other currencies and none for the asked one.
    NoPriceInCurrency,
    /// A currency option has no tiers to evaluate.
    TiersUnavailable,
    /// A one-time price while `include_one_time` is off.
    OneTimeExcluded,
}

/// One tier of a tiered price, in minor units of the currency used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CatalogTier {
    /// Upper bound of the tier; none for the last tier.
    pub up_to: Option<i64>,
    /// Price of one unit in the tier, a decimal string in minor units.
    pub unit_amount_decimal: Option<String>,
    /// Flat fee of the tier, a decimal string in minor units.
    pub flat_amount_decimal: Option<String>,
}

/// Divide-and-round of the quantity (cannot be combined with tiers).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TransformQuantity {
    /// The divisor.
    pub divide_by: i64,
    /// `up` or `down`.
    pub round: String,
}

/// One price of the catalog, with the fields a deal snapshots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CatalogPrice {
    /// Short key of the source (unique per project, so not an identity across projects).
    pub source_key: String,
    /// Row id of the source: the identity a consumer keeps (PJ8h); none from an implementation
    /// that does not know it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<Uuid>,
    /// Stripe price id.
    pub price_id: String,
    /// Stripe product id.
    pub product_id: String,
    /// Product name.
    pub product_name: String,
    /// Price nickname.
    pub nickname: Option<String>,
    /// Price lookup key.
    pub lookup_key: Option<String>,
    /// The currency used, after `currency_options`.
    pub currency: String,
    /// `per_unit` or `tiered`.
    pub billing_scheme: String,
    /// `graduated` or `volume` for a tiered price.
    pub tiers_mode: Option<String>,
    /// Price of one unit, a decimal string in minor units.
    pub unit_amount_decimal: Option<String>,
    /// Tiers of the currency used.
    pub tiers: Vec<CatalogTier>,
    /// Quantity transform, when the price has one.
    pub transform_quantity: Option<TransformQuantity>,
    /// `day`, `week`, `month` or `year` for a recurring price.
    pub interval: Option<String>,
    /// Number of intervals between bills.
    pub interval_count: Option<i64>,
    /// `recurring` or `one_time`.
    pub price_type: String,
    /// `licensed` or `metered` for a recurring price.
    pub usage_type: Option<String>,
    /// Whether the price is active in Stripe.
    pub active: bool,
    /// Currencies the price can be priced in (its own and every option).
    pub currencies: Vec<String>,
    /// Hash of the snapshot fields; equals the hash in `revenue.price.changed`.
    pub snapshot_hash: String,
    /// Why the price is not offered; none when it is.
    pub not_offered: Option<NotOffered>,
}

/// A product of the catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CatalogProduct {
    /// Short key of the source.
    pub source_key: String,
    /// Stripe product id.
    pub product_id: String,
    /// Name.
    pub name: String,
    /// Whether the product is active.
    pub active: bool,
    /// What a quantity counts (`seat`).
    pub unit_label: Option<String>,
}

/// One page of prices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CatalogPage {
    /// The prices, ordered by price id.
    pub items: Vec<CatalogPrice>,
    /// Cursor of the next page; none on the last page.
    pub next_cursor: Option<String>,
}

/// `GET /api/v1/revenue/catalog/products`: the products, ordered by product id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CatalogProductList {
    /// The products.
    pub items: Vec<CatalogProduct>,
}

/// A Stripe source the catalog can be read from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CatalogSource {
    /// Short key of the source.
    pub key: String,
    /// Its name.
    pub label: String,
}

/// `GET /api/v1/revenue/catalog`: whether prices can be read here, and from which accounts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CatalogState {
    /// Whether this server has the analytics store the prices are kept in. Without it no source
    /// can offer a price.
    pub available: bool,
    /// The connected Stripe sources of the project, ordered by key.
    pub sources: Vec<CatalogSource>,
}

/// The price catalog. Every method needs `revenue:read` and no data class (s9); `Disabled` while
/// the module gate is off.
#[wrapt_core::contract]
#[async_trait]
pub trait RevenueCatalog: Send + Sync {
    /// Prices, filtered and paged.
    ///
    /// # Errors
    /// `Forbidden`, `NotFound` (unknown source), `SourceAmbiguous`, `NoSource`, `Invalid`,
    /// `Disabled`, `Unavailable` (ClickHouse down).
    async fn catalog_prices(&self, cx: &Ctx, q: &CatalogQuery)
    -> Result<CatalogPage, RevenueError>;

    /// One price in the asked currency (its own when `currency` is none).
    ///
    /// # Errors
    /// As [`catalog_prices`](Self::catalog_prices), and `NotFound` for an unknown price.
    async fn catalog_price(
        &self,
        cx: &Ctx,
        source: Option<&str>,
        price_id: &str,
        currency: Option<&str>,
    ) -> Result<CatalogPrice, RevenueError>;

    /// As [`catalog_price`](Self::catalog_price) in a project (ADR-0112, PJ7 decision 7): the
    /// source fallback is "the only source of the project". The default ignores the project and
    /// delegates, so implementations that are not project-aware (fakes) stay as they are.
    ///
    /// # Errors
    /// As [`catalog_price`](Self::catalog_price), and the project errors.
    async fn catalog_price_in_project(
        &self,
        cx: &Ctx,
        project: Option<&str>,
        source: Option<&str>,
        price_id: &str,
        currency: Option<&str>,
    ) -> Result<CatalogPrice, RevenueError> {
        let _ = project;
        self.catalog_price(cx, source, price_id, currency).await
    }

    /// One price of the source with row id `source_id`, in the asked currency (PJ8h): the key-free
    /// read a consumer that kept the id uses. A source the caller does not reach is `NotFound`.
    ///
    /// # Errors
    /// As [`catalog_price`](Self::catalog_price).
    async fn catalog_price_by_source_id(
        &self,
        cx: &Ctx,
        source_id: Uuid,
        price_id: &str,
        currency: Option<&str>,
    ) -> Result<CatalogPrice, RevenueError>;

    /// Products, optionally filtered by a text.
    ///
    /// # Errors
    /// As [`catalog_prices`](Self::catalog_prices).
    async fn catalog_products(
        &self,
        cx: &Ctx,
        source: Option<&str>,
        q: Option<&str>,
    ) -> Result<Vec<CatalogProduct>, RevenueError>;

    /// As [`catalog_products`](Self::catalog_products) in a project; the default ignores the
    /// project and delegates.
    ///
    /// # Errors
    /// As [`catalog_products`](Self::catalog_products), and the project errors.
    async fn catalog_products_in_project(
        &self,
        cx: &Ctx,
        project: Option<&str>,
        source: Option<&str>,
        q: Option<&str>,
    ) -> Result<Vec<CatalogProduct>, RevenueError> {
        let _ = project;
        self.catalog_products(cx, source, q).await
    }
}
