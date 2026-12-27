//! Runtime settings of the analytics module: the kill switch (module author guide §11, plan DT3
//! D16), the metric certifier groups (plan DT4 D6) and the query pool sizes (plan DT4 D16).

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::FieldError;
use wrapt_settings::{Gate, SettingKey, SettingSpec, SettingValue};

/// Client-visible kill switch, on by default.
pub const ENABLED: SettingKey<Gate> = SettingKey::new("analytics.enabled", Gate::on);

/// The pre/post impact readouts and the panel that shows them (plan DT6 D7, PRD-07 section 16:
/// the recommended default is on). Off: `impact:query` answers `409 readouts_disabled`, the
/// refresh job idles and the screens show markers only.
pub const ATTRIBUTION_READOUTS: SettingKey<Gate> =
    SettingKey::new("analytics.attribution_readouts", Gate::on);

/// Who certifies metrics, per namespace (plan DT4 D6). Choosing the people is up to the company
/// (PRD-07 section 16), so the default is empty: until an admin sets a namespace's group,
/// `:certify` answers `409 certifiers_not_configured` and every metric stays `draft`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct MetricCertifiers(
    #[schemars(with = "BTreeMap<String, Vec<String>>")] pub BTreeMap<String, Vec<Uuid>>,
);

impl MetricCertifiers {
    /// The user ids that may certify metrics of `namespace`; empty when none are configured.
    #[must_use]
    pub fn group(&self, namespace: &str) -> &[Uuid] {
        self.0.get(namespace).map_or(&[], Vec::as_slice)
    }
}

impl SettingValue for MetricCertifiers {
    fn check(&self) -> Result<(), Vec<FieldError>> {
        let mut errors = Vec::new();
        for (namespace, users) in &self.0 {
            if namespace.is_empty() || namespace.chars().count() > 100 {
                errors.push(FieldError::new(
                    format!("/value/{namespace}"),
                    "invalid_namespace",
                    "a namespace is 1 to 100 characters",
                ));
            }
            if users.len() > 50 {
                errors.push(FieldError::new(
                    format!("/value/{namespace}"),
                    "too_many",
                    "a certifier group has at most 50 members",
                ));
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }

    fn normalize(&mut self) {
        for users in self.0.values_mut() {
            users.sort_unstable();
            users.dedup();
        }
    }
}

/// `analytics.metric_certifiers`: namespace to certifier user ids, admin only, default empty.
pub const METRIC_CERTIFIERS: SettingKey<MetricCertifiers> =
    SettingKey::new("analytics.metric_certifiers", MetricCertifiers::default);

/// Concurrent queries of agents and loop runs (plan DT4 D16). A constant rather than a setting:
/// the pools are sized with the ClickHouse user profile, which is deployment configuration
/// (GO1), and a runtime knob would let a setting outgrow the server's limits.
pub const AGENT_QUERY_POOL: usize = 4;
/// Concurrent queries of everyone else (plan DT4 D16).
pub const UI_QUERY_POOL: usize = 16;

/// Runtime settings registered by the root-owned analytics adapter.
#[must_use]
pub fn settings() -> Vec<SettingSpec> {
    vec![
        ENABLED
            .spec()
            .admin_only(false)
            .description("Kill switch for the analytics module")
            .build(),
        ATTRIBUTION_READOUTS
            .spec()
            .admin_only(false)
            .description("Pre/post impact readouts of changes (off: markers only)")
            .build(),
        METRIC_CERTIFIERS
            .spec()
            .admin_only(true)
            .description(
                "Metric certifier groups: namespace to the user ids who may certify its metrics",
            )
            .build(),
    ]
}
