//! The price snapshot a deal evaluates (plain data; mapped from the Revenue catalog elsewhere).

/// One tier of a tiered price; amounts are decimal strings in minor units.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotTier {
    /// Upper bound of the tier; none for the last tier.
    pub up_to: Option<i64>,
    /// Price of one unit in the tier.
    pub unit_amount_decimal: Option<String>,
    /// Flat fee of the tier.
    pub flat_amount_decimal: Option<String>,
}

/// `transform_quantity`: divide the quantity and round.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotTransform {
    /// The divisor.
    pub divide_by: i64,
    /// `up` or `down`.
    pub round: String,
}

/// The fields of a Stripe price that decide its amount.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PriceSnapshot {
    /// The currency the amounts are in (lower case).
    pub currency: String,
    /// `per_unit` or `tiered`.
    pub billing_scheme: String,
    /// `graduated` or `volume` for a tiered price.
    pub tiers_mode: Option<String>,
    /// Price of one unit, a decimal string in minor units.
    pub unit_amount_decimal: Option<String>,
    /// Tiers, ordered by `up_to`.
    pub tiers: Vec<SnapshotTier>,
    /// Quantity transform.
    pub transform_quantity: Option<SnapshotTransform>,
    /// `day`, `week`, `month` or `year` for a recurring price.
    pub interval: Option<String>,
    /// Intervals between bills.
    pub interval_count: Option<i64>,
    /// `recurring` or `one_time`.
    pub price_type: String,
}

impl From<&wrapt_revenue_api::CatalogPrice> for PriceSnapshot {
    /// The fields of a catalog price that decide its amount.
    fn from(p: &wrapt_revenue_api::CatalogPrice) -> Self {
        Self {
            currency: p.currency.to_ascii_lowercase(),
            billing_scheme: p.billing_scheme.clone(),
            tiers_mode: p.tiers_mode.clone(),
            unit_amount_decimal: p.unit_amount_decimal.clone(),
            tiers: p
                .tiers
                .iter()
                .map(|t| SnapshotTier {
                    up_to: t.up_to,
                    unit_amount_decimal: t.unit_amount_decimal.clone(),
                    flat_amount_decimal: t.flat_amount_decimal.clone(),
                })
                .collect(),
            transform_quantity: p.transform_quantity.as_ref().map(|t| SnapshotTransform {
                divide_by: t.divide_by,
                round: t.round.clone(),
            }),
            interval: p.interval.clone(),
            interval_count: p.interval_count,
            price_type: p.price_type.clone(),
        }
    }
}
