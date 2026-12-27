//! Runtime gate and retention window (CC4 D19, module author guide section 11).

use wrapt_core::FieldError;
use wrapt_settings::{Gate, SettingKey, SettingSpec};

/// Client-visible kill switch, on by default and enforced first by every service operation,
/// the C4 and C6 calls included.
pub const ENABLED: SettingKey<Gate> = SettingKey::new("crm.enabled", Gate::on);
/// Admin-only age in months after which a person without a deal becomes a review candidate
/// (ADR-0019 section 2); 1 through 240.
pub const PERSON_RETENTION_MONTHS: SettingKey<u32> =
    SettingKey::new("crm.person_retention_months", || 24);

/// Admin-only, off by default: a company whose `source` is empty gets the first touch of the
/// person Web identifies there, as `Web: <channel>` or `Web: <channel> / <source>` (DT5c D15,
/// PRD-06 WEB-FR-35).
pub const WEB_LEAD_SOURCE: SettingKey<Gate> = SettingKey::new("crm.web_lead_source", Gate::off);

fn retention_months(value: &u32) -> Result<(), Vec<FieldError>> {
    if (1..=240).contains(value) {
        Ok(())
    } else {
        Err(vec![FieldError::new(
            "/value",
            "out_of_range",
            "Retention must be between 1 and 240 months.",
        )])
    }
}

/// Runtime settings registered by the root-owned CRM adapter.
#[must_use]
pub fn settings() -> Vec<SettingSpec> {
    vec![
        ENABLED
            .spec()
            .admin_only(false)
            .description("Kill switch for the CRM module")
            .build(),
        PERSON_RETENTION_MONTHS
            .spec()
            .description("Months without activity before a person without a deal is offered for retention review")
            .validate(retention_months)
            .build(),
        WEB_LEAD_SOURCE
            .spec()
            .description("Record a company's first web touch as its lead source when it has none")
            .build(),
    ]
}
