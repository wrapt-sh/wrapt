//! Audited admin route settings and per-call merge validation (plan D11).

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use wrapt_ai_api::{AiError, Effort, Model, Residency, RouteSpec};
use wrapt_core::FieldError;
use wrapt_settings::{SettingKey, SettingSpec, SettingValue};

use crate::{
    metrics::Metrics,
    provider::Capabilities,
    registry::{capability_errors, valid_route_id},
};

/// Admin-selectable route fields. Prompt text and other code policy cannot be overridden.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RouteOverride {
    /// Override the requested model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<Model>,
    /// Override the explicit inference effort.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    /// Override the provider id when that provider is available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Temporarily disable all calls to the route.
    #[serde(default)]
    pub disabled: bool,
}

/// Route-id-indexed admin overrides; unknown members of an entry are rejected.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct RouteOverrides(pub BTreeMap<String, RouteOverride>);

impl SettingValue for RouteOverrides {}

/// Runtime setting registered by the AI platform service, empty by default.
pub const ROUTE_OVERRIDES: SettingKey<RouteOverrides> =
    SettingKey::new("ai.route_overrides", RouteOverrides::default);

/// Admin-only registration metadata and registry-independent write validation.
#[must_use]
pub fn route_overrides_spec() -> SettingSpec {
    ROUTE_OVERRIDES
        .spec()
        .description("Override AI route model, effort or provider, or disable a route.")
        .admin_only(true)
        .validate(validate_overrides)
        .build()
}

fn validate_overrides(overrides: &RouteOverrides) -> Result<(), Vec<FieldError>> {
    let mut errors = Vec::new();
    for (route, entry) in &overrides.0 {
        // Do not reproduce malformed, potentially content-bearing keys in diagnostics.
        if !valid_route_id(route) {
            errors.push(FieldError::new(
                "",
                "invalid_route",
                "invalid route id grammar",
            ));
        }
        if entry
            .provider
            .as_deref()
            .is_some_and(|id| id != "anthropic")
        {
            errors.push(FieldError::new(
                "",
                "unknown_provider",
                "unknown AI provider id",
            ));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// A code declaration after an accepted override, with the selected provider id.
#[derive(Debug, Clone)]
pub struct EffectiveRoute {
    /// The merged declaration; prompt and policy fields remain code-reviewed.
    pub spec: RouteSpec,
    /// The provider satisfying this declaration.
    pub provider: String,
}

/// Merges an override atomically. Invalid overrides are ignored and counted by route.
///
/// # Errors
/// Disabled routes, an invalid code declaration, or unavailable provider capabilities.
pub fn effective(
    spec: &RouteSpec,
    override_: Option<&RouteOverride>,
    capabilities: &Capabilities,
    provider_id: &str,
) -> Result<EffectiveRoute, AiError> {
    effective_with_metrics(
        spec,
        override_,
        capabilities,
        provider_id,
        Metrics::global(),
    )
}

pub(crate) fn effective_with_metrics(
    spec: &RouteSpec,
    override_: Option<&RouteOverride>,
    capabilities: &Capabilities,
    provider_id: &str,
    metrics: &Metrics,
) -> Result<EffectiveRoute, AiError> {
    if override_.is_some_and(|entry| entry.disabled) {
        return Err(AiError::RouteDisabled);
    }
    if provider_id != "anthropic" && !(cfg!(feature = "testing") && provider_id == "fake") {
        return Err(AiError::InvalidRequest);
    }
    spec.validate().map_err(|_| AiError::InvalidRequest)?;
    if !capability_errors(spec, capabilities).is_empty() {
        return Err(
            if spec.residency == Residency::EuOnly && !capabilities.eu_residency {
                AiError::Residency
            } else {
                AiError::InvalidRequest
            },
        );
    }
    let mut merged = *spec;
    if let Some(entry) = override_ {
        merged.model = entry.model.unwrap_or(spec.model);
        merged.effort = entry.effort.unwrap_or(spec.effort);
        let provider_valid = entry.provider.as_deref().is_none_or(|id| id == provider_id);
        if !provider_valid
            || merged.validate().is_err()
            || !capability_errors(&merged, capabilities).is_empty()
        {
            tracing::error!(route = spec.id, "AI route override rejected");
            metrics.inc_override_rejected(spec.id);
            merged = *spec;
        }
    }
    Ok(EffectiveRoute {
        spec: merged,
        provider: provider_id.to_owned(),
    })
}
