//! GAQL query builders (reads only) and the `utm_campaign` extraction.
//!
//! Every query starts with `SELECT`; dates are validated `YYYY-MM-DD` literals, so nothing a
//! caller passes can add GAQL.

use std::fmt;
use std::str::FromStr;

use wrapt_core::time::Date;

/// Why a query could not be built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GaqlError(pub &'static str);

impl fmt::Display for GaqlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for GaqlError {}

const METRICS: &str = "metrics.cost_micros, metrics.impressions, metrics.clicks";

/// A validated window: both ends `YYYY-MM-DD` and `from <= to`.
fn window(from: &str, to: &str) -> Result<(String, String), GaqlError> {
    let a =
        Date::from_str(from).map_err(|_| GaqlError("the window start is not a YYYY-MM-DD date"))?;
    let b = Date::from_str(to).map_err(|_| GaqlError("the window end is not a YYYY-MM-DD date"))?;
    if a > b {
        return Err(GaqlError("the window ends before it starts"));
    }
    Ok((a.to_string(), b.to_string()))
}

/// Campaign totals per day (every campaign type, Performance Max included).
///
/// # Errors
/// A bad or inverted window.
pub fn campaign_report(from: &str, to: &str) -> Result<String, GaqlError> {
    let (a, b) = window(from, to)?;
    Ok(format!(
        "SELECT campaign.id, campaign.name, campaign.tracking_url_template, \
         campaign.final_url_suffix, segments.date, {METRICS} \
         FROM campaign WHERE segments.date BETWEEN '{a}' AND '{b}' \
         ORDER BY segments.date, campaign.id"
    ))
}

/// Ad-group rows per day.
///
/// # Errors
/// A bad or inverted window.
pub fn ad_group_report(from: &str, to: &str) -> Result<String, GaqlError> {
    let (a, b) = window(from, to)?;
    Ok(format!(
        "SELECT ad_group.id, ad_group.name, ad_group.tracking_url_template, campaign.id, \
         segments.date, {METRICS} \
         FROM ad_group WHERE segments.date BETWEEN '{a}' AND '{b}' \
         ORDER BY segments.date, ad_group.id"
    ))
}

/// The account's own facts (id, name, currency, time zone, whether it is a manager).
#[must_use]
pub const fn customer_facts() -> &'static str {
    "SELECT customer.id, customer.descriptive_name, customer.currency_code, \
     customer.time_zone, customer.manager FROM customer"
}

/// A manager's client tree.
#[must_use]
pub const fn customer_clients() -> &'static str {
    "SELECT customer_client.id, customer_client.descriptive_name, \
     customer_client.currency_code, customer_client.time_zone, customer_client.manager, \
     customer_client.status, customer_client.level FROM customer_client"
}

/// The `utm_campaign` values of a campaign's or ad group's `tracking_url_template` and
/// `final_url_suffix`: query-string parameters, URL-decoded, de-duplicated, in order. Empty
/// values and ValueTrack placeholders (`{campaignid}`) are not values.
#[must_use]
pub fn utm_campaign_values(template: Option<&str>, suffix: Option<&str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for text in [template, suffix].into_iter().flatten() {
        let query = match text.split_once('?') {
            Some((_, rest)) => rest,
            // A suffix is a bare query string; a template without `?` has none.
            None if text.contains('=') && !text.contains("{lpurl}") => text,
            None => continue,
        };
        let query = query.split('#').next().unwrap_or_default();
        for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
            if key == "utm_campaign"
                && !value.is_empty()
                && !value.contains('{')
                && !out.iter().any(|v| *v == value)
            {
                out.push(value.into_owned());
            }
        }
    }
    out
}
