//! Runtime settings (plan D4, D18, D25, module author guide section 11).

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::FieldError;
use wrapt_settings::{Gate, SettingKey, SettingSpec, SettingValue};

/// Client-visible kill switch, on by default and enforced first by every service operation.
pub const ENABLED: SettingKey<Gate> = SettingKey::new("ab.enabled", Gate::on);
/// Reviewer user ids (O1); empty means every admin.
pub const REVIEWERS: SettingKey<Reviewers> = SettingKey::new("ab.reviewers", Reviewers::default);
/// Who may approve an experiment they own (O1).
pub const SELF_APPROVAL: SettingKey<SelfApproval> =
    SettingKey::new("ab.self_approval", || SelfApproval::BelowTwoReviewers);
/// Property slug to the users who may change `production` flags; a property without an entry
/// falls back to reviewers and admins.
pub const FLAG_WRITERS: SettingKey<FlagWriters> =
    SettingKey::new("ab.flag_writers", FlagWriters::default);
/// The environments a flag has rules for.
pub const ENVIRONMENTS: SettingKey<Environments> =
    SettingKey::new("ab.environments", Environments::default);
/// Whether the launch checklist asks for an A/A test per property (O2).
pub const AA_POLICY: SettingKey<AaPolicy> =
    SettingKey::new("ab.aa_policy", || AaPolicy::Recommended);
/// Planning defaults (O3).
pub const DEFAULTS: SettingKey<Defaults> = SettingKey::new("ab.defaults", Defaults::default);
/// Whether results carry the one-sided "chance to beat control" (O4).
pub const SHOW_CHANCE_TO_BEAT: SettingKey<bool> =
    SettingKey::new("ab.show_chance_to_beat", || false);
/// How units without analytics consent are treated (O5); only `not_enrolled` exists.
pub const CONSENT_OPTION: SettingKey<String> =
    SettingKey::new("ab.consent_option", || "not_enrolled".to_owned());

/// Reviewer user ids.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct Reviewers(#[schemars(with = "Vec<String>")] pub Vec<Uuid>);
impl SettingValue for Reviewers {
    fn normalize(&mut self) {
        self.0.sort();
        self.0.dedup();
    }
}

/// O1: how an owner's own experiment is approved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SelfApproval {
    /// A reviewer other than the owner always approves.
    AlwaysOther,
    /// The owner may approve while the active reviewer group has fewer than two people.
    BelowTwoReviewers,
    /// A person's submission approves it.
    NoReview,
}
impl SettingValue for SelfApproval {}

/// Property slug to flag writers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct FlagWriters(
    #[schemars(with = "BTreeMap<String, Vec<String>>")] pub BTreeMap<String, Vec<Uuid>>,
);
impl SettingValue for FlagWriters {}

/// Flag environments, lower-case slugs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct Environments(pub Vec<String>);
impl Default for Environments {
    fn default() -> Self {
        Self(
            ["production", "staging", "development"]
                .map(str::to_owned)
                .to_vec(),
        )
    }
}
impl SettingValue for Environments {
    fn check(&self) -> Result<(), Vec<FieldError>> {
        let ok = !self.0.is_empty()
            && self.0.len() <= 8
            && self.0.iter().any(|e| e == "production")
            && self.0.iter().all(|e| {
                !e.is_empty()
                    && e.len() <= 32
                    && e.starts_with(|c: char| c.is_ascii_lowercase())
                    && e.chars().all(|c| {
                        c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_'
                    })
            });
        if ok {
            Ok(())
        } else {
            Err(vec![FieldError::new(
                "/value",
                "invalid_environments",
                "Give 1 to 8 lower-case environment names including production.",
            )])
        }
    }
}

/// O2: the A/A test policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AaPolicy {
    /// A passed A/A test is required; waivers are refused.
    Mandatory,
    /// A passed A/A test or a recorded waiver completes the checklist item.
    Recommended,
    /// The checklist has no A/A item.
    None,
}
impl SettingValue for AaPolicy {}

/// O3: planning defaults.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Defaults {
    /// Significance level.
    pub alpha: f64,
    /// Power.
    pub power: f64,
    /// Non-inferiority margin for guardrails, relative.
    pub ni_margin: f64,
    /// The longest planned duration before the planner warns.
    pub max_duration_days: u32,
}
impl Default for Defaults {
    fn default() -> Self {
        Self {
            alpha: 0.05,
            power: 0.8,
            ni_margin: 0.02,
            max_duration_days: 42,
        }
    }
}
impl SettingValue for Defaults {
    fn check(&self) -> Result<(), Vec<FieldError>> {
        let mut errors = Vec::new();
        for (pointer, v) in [("/value/alpha", self.alpha), ("/value/power", self.power)] {
            if !(v > 0.0 && v < 1.0) {
                errors.push(FieldError::new(
                    pointer,
                    "out_of_range",
                    "The value must be above 0 and below 1.",
                ));
            }
        }
        if !(self.ni_margin >= 0.0 && self.ni_margin < 1.0) {
            errors.push(FieldError::new(
                "/value/ni_margin",
                "out_of_range",
                "The margin must be at least 0 and below 1.",
            ));
        }
        if !(1..=365).contains(&self.max_duration_days) {
            errors.push(FieldError::new(
                "/value/max_duration_days",
                "out_of_range",
                "The duration must be between 1 and 365 days.",
            ));
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

fn consent_option(value: &String) -> Result<(), Vec<FieldError>> {
    if value == "not_enrolled" {
        Ok(())
    } else {
        Err(vec![FieldError::new(
            "/value",
            "unsupported",
            "Only not_enrolled is supported.",
        )])
    }
}

/// Runtime settings registered by the root-owned A/B tests adapter.
#[must_use]
pub fn settings() -> Vec<SettingSpec> {
    vec![
        ENABLED
            .spec()
            .admin_only(false)
            .description("Kill switch for the A/B tests module")
            .build(),
        REVIEWERS
            .spec()
            .description("Users who review and approve experiments; empty means every admin")
            .build(),
        SELF_APPROVAL
            .spec()
            .description("Whether an owner may approve their own experiment")
            .build(),
        FLAG_WRITERS
            .spec()
            .description("Property slug to users who may change production flags")
            .build(),
        ENVIRONMENTS
            .spec()
            .description("Environments a flag has rules for")
            .build(),
        AA_POLICY
            .spec()
            .description("Whether the launch checklist asks for an A/A test per property")
            .build(),
        DEFAULTS
            .spec()
            .description(
                "Planning defaults: alpha, power, non-inferiority margin, maximum duration",
            )
            .build(),
        SHOW_CHANCE_TO_BEAT
            .spec()
            .admin_only(false)
            .description("Show the one-sided chance to beat control beside the interval")
            .build(),
        CONSENT_OPTION
            .spec()
            .description("How units without analytics consent are treated")
            .validate(consent_option)
            .build(),
    ]
}
