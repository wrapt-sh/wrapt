//! The product settings (module author guide §11, plan DT6 D9): the `product.enabled` kill
//! switch, checked first by every service method, the default dashboard's slug and the Workspaces
//! definition of "active" and of the account metric columns (DT6b I3).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use wrapt_core::FieldError;
use wrapt_settings::{Gate, SettingKey, SettingSpec, SettingValue};

/// Client-visible kill switch, on by default.
pub const ENABLED: SettingKey<Gate> = SettingKey::new("product.enabled", Gate::on);

/// The slug of the dashboard the Product screen opens first.
pub const DEFAULT_DASHBOARD: SettingKey<String> =
    SettingKey::new("product.default_dashboard", || "product-health".to_owned());

/// `product.workspaces`: which events make a user active, and the account metric columns.
pub const WORKSPACES: SettingKey<WorkspaceSettings> =
    SettingKey::new("product.workspaces", WorkspaceSettings::default);

/// What a user must do to count as active, and the columns after weekly active users.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceSettings {
    /// The core-action events: a user who did one of them in the window is active (the events of
    /// the certified metric "Weekly active workspaces"). At least one.
    pub active_events: Vec<String>,
    /// Up to four account metric columns.
    pub metrics: Vec<WorkspaceMetricSetting>,
}

/// One account metric column: an event counted per account over the last seven days.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceMetricSetting {
    /// The column key (`a-z`, `0-9`, `_`).
    pub key: String,
    /// The header.
    pub label: String,
    /// The event.
    pub event: String,
    /// `count` of events (the default) or `unique` users.
    #[serde(default)]
    pub measure: WorkspaceMeasure,
}

/// How a column counts its event.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceMeasure {
    /// Events.
    #[default]
    Count,
    /// Distinct users.
    Unique,
}

impl Default for WorkspaceSettings {
    /// The mockup's two columns and the core actions of the seeded catalog.
    fn default() -> Self {
        let metric = |key: &str, label: &str, event: &str| WorkspaceMetricSetting {
            key: key.to_owned(),
            label: label.to_owned(),
            event: event.to_owned(),
            measure: WorkspaceMeasure::Count,
        };
        Self {
            active_events: [
                "import_started",
                "quality_check_run",
                "source_linked",
                "report_generated",
            ]
            .map(str::to_owned)
            .to_vec(),
            metrics: vec![
                metric("imports", "Imports, 7d", "import_started"),
                metric(
                    "quality_check_runs",
                    "Quality Check runs, 7d",
                    "quality_check_run",
                ),
            ],
        }
    }
}

fn plain_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 200 && s.chars().all(|c| !c.is_control() && !c.is_whitespace())
}

impl SettingValue for WorkspaceSettings {
    fn check(&self) -> Result<(), Vec<FieldError>> {
        let mut errors = Vec::new();
        if self.active_events.is_empty() || self.active_events.len() > 20 {
            errors.push(FieldError::new(
                "/active_events",
                "invalid_length",
                "name 1 to 20 events",
            ));
        }
        for (i, e) in self.active_events.iter().enumerate() {
            if !plain_name(e) {
                errors.push(FieldError::new(
                    format!("/active_events/{i}"),
                    "invalid_event",
                    "an event name has no spaces",
                ));
            }
        }
        if self.metrics.len() > 4 {
            errors.push(FieldError::new(
                "/metrics",
                "too_many",
                "at most 4 account metrics",
            ));
        }
        for (i, m) in self.metrics.iter().enumerate() {
            let key_ok = !m.key.is_empty()
                && m.key.len() <= 40
                && m.key
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
            if !key_ok {
                errors.push(FieldError::new(
                    format!("/metrics/{i}/key"),
                    "invalid_key",
                    "a key is 1 to 40 characters of a-z, 0-9 and _",
                ));
            }
            if m.label.trim().is_empty() || m.label.chars().count() > 60 {
                errors.push(FieldError::new(
                    format!("/metrics/{i}/label"),
                    "invalid_label",
                    "a label is 1 to 60 characters",
                ));
            }
            if !plain_name(&m.event) {
                errors.push(FieldError::new(
                    format!("/metrics/{i}/event"),
                    "invalid_event",
                    "an event name has no spaces",
                ));
            }
        }
        let mut seen = std::collections::BTreeSet::new();
        for (i, m) in self.metrics.iter().enumerate() {
            if !seen.insert(&m.key) {
                errors.push(FieldError::new(
                    format!("/metrics/{i}/key"),
                    "duplicate_key",
                    "each metric has its own key",
                ));
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

/// Runtime settings registered by the root-owned product adapter.
#[must_use]
pub fn settings() -> Vec<SettingSpec> {
    vec![
        ENABLED
            .spec()
            .admin_only(false)
            .description("Kill switch for the product analytics module")
            .build(),
        DEFAULT_DASHBOARD
            .spec()
            .admin_only(false)
            .description("Slug of the dashboard the Product screen opens first")
            .build(),
        WORKSPACES
            .spec()
            .admin_only(true)
            .description(
                "Workspaces: the events that make a user active and up to four account metric columns",
            )
            .build(),
    ]
}
