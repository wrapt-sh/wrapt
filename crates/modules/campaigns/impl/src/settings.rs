//! Runtime settings (module author guide section 11).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use wrapt_core::FieldError;
use wrapt_settings::{Gate, SettingKey, SettingSpec, SettingValue};

/// Client-visible kill switch, on by default and enforced first by every service operation.
pub const ENABLED: SettingKey<Gate> = SettingKey::new("campaigns.enabled", Gate::on);

/// The hosts a tracked link may lead to (plan amendment A2, ADR-0105).
pub const LINK_HOSTS: SettingKey<LinkHosts> =
    SettingKey::new("campaigns.link_hosts", LinkHosts::default);

/// Default lookback of a goal in days: how long before a conversion a touch still counts (1 to
/// 180; plan CM3a decision 3).
pub const LOOKBACK_DAYS: SettingKey<u32> = SettingKey::new("campaigns.lookback_days", || 90);

/// Pacing is `ahead` above this percent of the expected value.
pub const PACING_AHEAD_PCT: SettingKey<u32> = SettingKey::new("campaigns.pacing.ahead_pct", || 110);

/// Pacing is `behind` below this percent of the expected value.
pub const PACING_BEHIND_PCT: SettingKey<u32> =
    SettingKey::new("campaigns.pacing.behind_pct", || 90);

/// A guardrail is breached when its metric is worse than baseline by more than this percent.
pub const GUARDRAIL_TOLERANCE_PCT: SettingKey<u32> =
    SettingKey::new("campaigns.guardrail_tolerance_pct", || 10);

/// The Notes space (its id) where product feedback from partners goes; empty means the space
/// named "Product feedback" (plan section 3.8). The module never creates a space.
pub const PRODUCT_FEEDBACK_SPACE: SettingKey<String> =
    SettingKey::new("campaigns.product_feedback_space", String::new);

/// The company currency of campaign budgets and spend (ADR-0107, CM7a): three capital letters,
/// `USD` by default. The registry validates the shape only; the module endpoint
/// `POST /campaigns/currency:change` adds the state-aware refusal. `SettingSpec` has no flag that
/// hides a key from the generic settings API or makes it read-only (`admin_only` is visibility
/// only), so that API remains a second writer; the effect is bounded by the write validation.
pub const CURRENCY: SettingKey<String> = SettingKey::new("campaigns.currency", || "USD".to_owned());

/// Whether the ad-spend import may map an ad object by an exact naming convention (the name
/// starts with an exact campaign key such as `MC-12`, or contains an exact slug between
/// delimiters), after the `utm_campaign` rule (plan CM6a D5). Off by default; exact tokens only.
pub const IMPORT_NAMING_RULE: SettingKey<bool> =
    SettingKey::new("campaigns.import_naming_rule", || false);

/// Allowed destination hosts, lowercase. `example.com` is that host; `.example.com` is that host
/// and every subdomain of it. An empty list allows any host but only over https, and every
/// tracked link made then carries the `campaigns.link_hosts_unset` warning.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct LinkHosts(pub Vec<String>);

fn valid_entry(entry: &str) -> bool {
    let host = entry.strip_prefix('.').unwrap_or(entry);
    !host.is_empty()
        && host.len() <= 253
        && !host.starts_with(['.', '-'])
        && !host.ends_with(['.', '-'])
        && host
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
}

impl SettingValue for LinkHosts {
    fn normalize(&mut self) {
        for h in &mut self.0 {
            *h = h.trim().to_ascii_lowercase();
        }
        self.0.sort();
        self.0.dedup();
    }

    fn check(&self) -> Result<(), Vec<FieldError>> {
        if self.0.len() > 100 || !self.0.iter().all(|h| valid_entry(h)) {
            return Err(vec![FieldError::new(
                "",
                "invalid_value",
                "At most 100 hosts such as example.com or .example.com.",
            )]);
        }
        Ok(())
    }
}

impl LinkHosts {
    /// Whether `host` (lowercase) is allowed; an empty list allows every host.
    #[must_use]
    pub fn allows(&self, host: &str) -> bool {
        self.0.is_empty()
            || self.0.iter().any(|entry| match entry.strip_prefix('.') {
                Some(domain) => host == domain || host.ends_with(&format!(".{domain}")),
                None => host == entry,
            })
    }
}

/// Whether `v` is an ISO 4217 shaped code: exactly three capital ASCII letters.
#[must_use]
pub fn is_currency_code(v: &str) -> bool {
    v.len() == 3 && v.bytes().all(|b| b.is_ascii_uppercase())
}

#[allow(clippy::ptr_arg)] // the validator type is `fn(&T)` with `T = String`
fn currency(v: &String) -> Result<(), Vec<FieldError>> {
    is_currency_code(v).then_some(()).ok_or_else(|| {
        vec![FieldError::new(
            "/value",
            "invalid_value",
            "The currency is three capital letters, such as USD.",
        )]
    })
}

fn out_of_range(message: &'static str) -> Vec<FieldError> {
    vec![FieldError::new("/value", "out_of_range", message)]
}

fn lookback(v: &u32) -> Result<(), Vec<FieldError>> {
    (1..=180)
        .contains(v)
        .then_some(())
        .ok_or_else(|| out_of_range("The lookback must be between 1 and 180 days."))
}

fn ahead(v: &u32) -> Result<(), Vec<FieldError>> {
    (100..=1000)
        .contains(v)
        .then_some(())
        .ok_or_else(|| out_of_range("The threshold must be between 100 and 1000 percent."))
}

fn behind(v: &u32) -> Result<(), Vec<FieldError>> {
    (1..=100)
        .contains(v)
        .then_some(())
        .ok_or_else(|| out_of_range("The threshold must be between 1 and 100 percent."))
}

fn tolerance(v: &u32) -> Result<(), Vec<FieldError>> {
    (0..=100)
        .contains(v)
        .then_some(())
        .ok_or_else(|| out_of_range("The tolerance must be between 0 and 100 percent."))
}

/// Runtime settings registered by the root-owned Campaigns adapter.
#[must_use]
pub fn settings() -> Vec<SettingSpec> {
    vec![
        ENABLED
            .spec()
            .admin_only(false)
            .description("Kill switch for the Campaigns module")
            .build(),
        CURRENCY
            .spec()
            .description("Company currency of campaign budgets and spend: three capital letters")
            .validate(currency)
            .build(),
        IMPORT_NAMING_RULE
            .spec()
            .description(
                "Map imported ad objects by an exact campaign key or slug in their name (after the utm_campaign rule)",
            )
            .build(),
        LINK_HOSTS
            .spec()
            .description("Hosts a tracked link may lead to; empty allows any https host")
            .build(),
        LOOKBACK_DAYS
            .spec()
            .description(
                "Default days before a conversion that a campaign touch still counts (1 to 180)",
            )
            .validate(lookback)
            .build(),
        PACING_AHEAD_PCT
            .spec()
            .description("Goal pacing is ahead above this percent of the expected value")
            .validate(ahead)
            .build(),
        PACING_BEHIND_PCT
            .spec()
            .description("Goal pacing is behind below this percent of the expected value")
            .validate(behind)
            .build(),
        GUARDRAIL_TOLERANCE_PCT
            .spec()
            .description(
                "A guardrail is breached when worse than baseline by more than this percent",
            )
            .validate(tolerance)
            .build(),
        PRODUCT_FEEDBACK_SPACE
            .spec()
            .description(
                "Notes space (id) for product feedback from partners; empty uses the space named Product feedback",
            )
            .build(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_match_exactly_or_by_leading_dot_and_empty_allows_all() {
        let list = LinkHosts(vec!["example.com".into(), ".docs.example.org".into()]);
        for ok in ["example.com", "docs.example.org", "a.b.docs.example.org"] {
            assert!(list.allows(ok), "{ok}");
        }
        for bad in [
            "www.example.com",
            "evil-example.com",
            "example.org",
            "xdocs.example.org",
        ] {
            assert!(!list.allows(bad), "{bad}");
        }
        assert!(LinkHosts::default().allows("anything.example"));
    }

    #[test]
    fn entries_are_validated_and_normalized() {
        let mut v = LinkHosts(vec![" Example.COM ".into(), "example.com".into()]);
        v.normalize();
        assert_eq!(v.0, ["example.com"]);
        assert!(v.check().is_ok());
        for bad in [
            "",
            "ex ample.com",
            "https://example.com",
            "-a.com",
            "a..b/c",
        ] {
            assert!(LinkHosts(vec![bad.into()]).check().is_err(), "{bad}");
        }
    }
}
