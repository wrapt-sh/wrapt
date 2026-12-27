//! The settings of the signal rules (CC5 D6): typed, validated parameters and the administrator's
//! list and change calls. A rule's stored parameters are read through the same types the
//! validation produces, so what the administrator saved is what the rule evaluates.

use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use wrapt_authz::{Action, require_admin};
use wrapt_core::{Ctx, FieldError, Version};
use wrapt_crm_api::{
    CrmError, MovementType, PatchSignalRule, ProductHealth, SignalRule, SignalRuleKey,
};
use wrapt_events::audit::{AuditCategory, AuditDraft, AuditOutcome, record};

use crate::service::{Failure, Service, in_tx, is_agent, next_version, unavailable};

const MAX_STAGE_KEYS: usize = 20;
const MAX_COOLDOWN_DAYS: u32 = 365;

/// `pilot_activity_drop` parameters.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PilotDrop {
    pub(super) drop_pct: i64,
    pub(super) min_previous: i64,
    pub(super) stage_keys: Vec<String>,
}

/// `product_health_dropped` parameters.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HealthDropped {
    pub(super) states: Vec<String>,
    pub(super) stage_keys: Vec<String>,
    pub(super) paying: bool,
}

/// `revenue_movement` parameters.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RevenueRule {
    pub(super) notify_types: Vec<String>,
    pub(super) notify_at_or_below_cents: i64,
}

fn bad(pointer: &str, message: &str) -> FieldError {
    FieldError::new(pointer, "invalid_value", message)
}

fn stage_keys(params: &Value, errors: &mut Vec<FieldError>) {
    let pointer = "/params/stage_keys";
    let Some(list) = params.get("stage_keys") else {
        errors.push(bad(pointer, "stage_keys is required."));
        return;
    };
    let Some(list) = list.as_array() else {
        errors.push(bad(pointer, "stage_keys must be a list of stage keys."));
        return;
    };
    let ok = list.len() <= MAX_STAGE_KEYS
        && list.iter().all(|k| {
            k.as_str().is_some_and(|k| {
                k.len() <= 32
                    && k.starts_with(|c: char| c.is_ascii_lowercase())
                    && k.bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            })
        });
    if !ok {
        errors.push(bad(
            pointer,
            "stage_keys must hold up to 20 stage keys (lowercase letters, digits and underscores).",
        ));
    }
}

fn int_in(
    params: &Value,
    key: &str,
    range: std::ops::RangeInclusive<i64>,
    errors: &mut Vec<FieldError>,
) {
    let pointer = format!("/params/{key}");
    match params.get(key) {
        None => errors.push(bad(&pointer, &format!("{key} is required."))),
        Some(v) => match v.as_i64() {
            Some(n) if range.contains(&n) => {}
            _ => errors.push(bad(
                &pointer,
                &format!(
                    "{key} must be a whole number from {} to {}.",
                    range.start(),
                    range.end()
                ),
            )),
        },
    }
}

fn subset(params: &Value, key: &str, allowed: &[&str], errors: &mut Vec<FieldError>) {
    let pointer = format!("/params/{key}");
    let Some(list) = params.get(key) else {
        errors.push(bad(&pointer, &format!("{key} is required.")));
        return;
    };
    let ok = list.as_array().is_some_and(|l| {
        !l.is_empty()
            && l.iter()
                .all(|v| v.as_str().is_some_and(|v| allowed.contains(&v)))
    });
    if !ok {
        errors.push(bad(
            &pointer,
            &format!("{key} must be a non-empty list of: {}.", allowed.join(", ")),
        ));
    }
}

/// Checks `params` for `key`; every problem carries a JSON pointer under `/params`.
pub(super) fn validate(key: SignalRuleKey, params: &Value) -> Vec<FieldError> {
    let mut errors = Vec::new();
    let Some(object) = params.as_object() else {
        errors.push(bad("/params", "params must be an object."));
        return errors;
    };
    let known: &[&str] = match key {
        SignalRuleKey::PilotActivityDrop => &["drop_pct", "min_previous", "stage_keys"],
        SignalRuleKey::ProductHealthDropped => &["states", "stage_keys", "paying"],
        SignalRuleKey::RevenueMovement => &["notify_types", "notify_at_or_below_cents"],
        _ => &[],
    };
    for name in object.keys().filter(|k| !known.contains(&k.as_str())) {
        errors.push(bad(
            &format!("/params/{name}"),
            "This rule has no such parameter.",
        ));
    }
    match key {
        SignalRuleKey::PilotActivityDrop => {
            int_in(params, "drop_pct", 1..=100, &mut errors);
            int_in(params, "min_previous", 1..=1_000_000, &mut errors);
            stage_keys(params, &mut errors);
        }
        SignalRuleKey::ProductHealthDropped => {
            subset(
                params,
                "states",
                &[
                    ProductHealth::AtRisk.as_str(),
                    ProductHealth::Dormant.as_str(),
                ],
                &mut errors,
            );
            stage_keys(params, &mut errors);
            if !params.get("paying").is_some_and(Value::is_boolean) {
                errors.push(bad("/params/paying", "paying must be true or false."));
            }
        }
        SignalRuleKey::RevenueMovement => {
            let types: Vec<&str> = MovementType::ALL.iter().map(|t| t.as_str()).collect();
            subset(params, "notify_types", &types, &mut errors);
            int_in(
                params,
                "notify_at_or_below_cents",
                -1_000_000_000_000..=0,
                &mut errors,
            );
        }
        _ => {}
    }
    errors
}

/// A rule as stored.
#[derive(Debug, Clone)]
pub(super) struct RuleRow {
    pub(super) params: Value,
    pub(super) cooldown_days: i64,
}

impl RuleRow {
    /// The typed parameters, or `None` when the stored value does not fit (the rule then stays
    /// quiet instead of guessing).
    pub(super) fn typed<T: serde::de::DeserializeOwned>(&self) -> Option<T> {
        serde_json::from_value(self.params.clone()).ok()
    }
}

fn view(row: &sqlx::postgres::PgRow) -> Result<SignalRule, Failure> {
    let key: String = row.try_get("key")?;
    let cooldown: i64 = row.try_get("cooldown_days")?;
    Ok(SignalRule {
        key: SignalRuleKey::parse(&key).ok_or_else(|| Failure::Error(unavailable("rule key")))?,
        enabled: row.try_get("enabled")?,
        params: row.try_get("params")?,
        cooldown_days: u32::try_from(cooldown).unwrap_or(0),
        version: row.try_get("version")?,
    })
}

impl Service {
    fn rule_admin(&self, cx: &Ctx) -> Result<(), CrmError> {
        self.module_access(cx, Action::Admin)?;
        if is_agent(cx) {
            return Err(CrmError::Forbidden);
        }
        require_admin(cx.principal()).map_err(|_| CrmError::Forbidden)
    }

    pub(crate) async fn list_signal_rules(&self, cx: &Ctx) -> Result<Vec<SignalRule>, Failure> {
        self.rule_admin(cx)?;
        // The rules of the resolved project.
        let project = self.project(cx, false).await?;
        let mut tx = self.begin(cx).await?;
        let rows = sqlx::query(
            "SELECT key, enabled, params, cooldown_days, version FROM crm.signal_rule \
             WHERE project_id = $1",
        )
        .bind(project)
        .fetch_all(&mut *tx)
        .await?;
        let mut out = rows.iter().map(view).collect::<Result<Vec<_>, _>>()?;
        // The documented order, not the alphabet.
        out.sort_by_key(|r| {
            SignalRuleKey::ALL
                .iter()
                .position(|k| *k == r.key)
                .unwrap_or(usize::MAX)
        });
        Ok(out)
    }

    pub(crate) async fn patch_signal_rule(
        &self,
        cx: &Ctx,
        key: SignalRuleKey,
        patch: PatchSignalRule,
        expected: Option<Version>,
    ) -> Result<SignalRule, Failure> {
        self.rule_admin(cx)?;
        let project = self.project(cx, true).await?;
        self.writable(cx, Some(project)).await?;
        let mut errors = Vec::new();
        if let Some(params) = &patch.params {
            errors = validate(key, params);
        }
        if patch.cooldown_days.is_some_and(|d| d > MAX_COOLDOWN_DAYS) {
            errors.push(bad(
                "/cooldown_days",
                "The cooldown must be from 0 to 365 days.",
            ));
        }
        if !errors.is_empty() {
            return Err(CrmError::Invalid(errors).into());
        }
        let caller = cx.clone();
        in_tx(&self.deps.db, cx, move |tx| {
            let (patch, cx) = (patch.clone(), caller.clone());
            Box::pin(async move {
                let row = sqlx::query(
                    "SELECT key, enabled, params, cooldown_days, version FROM crm.signal_rule \
                     WHERE key = $1 AND project_id = $2 FOR UPDATE",
                )
                .bind(key.as_str())
                .bind(project)
                .fetch_optional(&mut **tx)
                .await?
                .ok_or(CrmError::NotFound)?;
                let current = view(&row)?;
                Service::stale(expected, current.version, uuid::Uuid::nil(), &current)?;
                let enabled = patch.enabled.unwrap_or(current.enabled);
                let params = patch
                    .params
                    .clone()
                    .unwrap_or_else(|| current.params.clone());
                let cooldown = patch.cooldown_days.unwrap_or(current.cooldown_days);
                let next = next_version(current.version)?;
                sqlx::query(
                    "UPDATE crm.signal_rule SET enabled = $2, params = $3, cooldown_days = $4, \
                     version = $5, updated_at = $6, updated_by = $7 WHERE key = $1",
                )
                .bind(key.as_str())
                .bind(enabled)
                .bind(&params)
                .bind(i64::from(cooldown))
                .bind(next)
                .bind(cx.now())
                .bind(cx.principal().user_id.as_uuid())
                .execute(&mut **tx)
                .await?;
                record(
                    tx,
                    AuditDraft::new(
                        AuditCategory::DomainWrite,
                        "crm.signal_rule_updated",
                        AuditOutcome::Success,
                    )
                    .details(json!({
                        "rule": key.as_str(),
                        "enabled": enabled,
                        "params_changed": params != current.params,
                        "cooldown_days": cooldown,
                    })),
                )
                .await?;
                Ok(SignalRule {
                    key,
                    enabled,
                    params,
                    cooldown_days: cooldown,
                    version: next,
                })
            })
        })
        .await
    }
}
