//! Retention overrides (plan D5): admin, step-up, audited; sweeper rules only.

use std::collections::BTreeMap;

use serde_json::json;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;
use wrapt_events::AuditCategory;
use wrapt_privacy_api::{OverrideView, Retention, RuleView};

use crate::audit;
use crate::error::{AdminResult, PrivacyAdminError};
use crate::service::Privacy;

/// The longest retention an override can set, in days (ten years).
pub const MAX_OVERRIDE_DAYS: u32 = 3_650;

type OverrideRow = (String, i32, String, Uuid, Timestamp);

impl Privacy {
    async fn overrides(&self) -> AdminResult<BTreeMap<String, OverrideView>> {
        let mut tx = self.read_tx().await?;
        let rows: Vec<OverrideRow> = sqlx::query_as(
            "SELECT rule, days, reason, set_by, set_at FROM privacy.retention_override",
        )
        .fetch_all(&mut *tx)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(rule, days, reason, set_by, set_at)| {
                (
                    rule,
                    OverrideView {
                        days,
                        reason,
                        set_by,
                        set_at,
                    },
                )
            })
            .collect())
    }

    fn rule_views(&self, overrides: &BTreeMap<String, OverrideView>) -> AdminResult<Vec<RuleView>> {
        let mut out = Vec::new();
        for entry in self.registry()?.entries() {
            for rule in &entry.retention {
                let override_ = overrides.get(rule.key).cloned();
                let effective = override_.as_ref().map_or_else(
                    || rule.default.to_string(),
                    |o| Retention::Days(u32::try_from(o.days).unwrap_or(0)).to_string(),
                );
                out.push(RuleView {
                    key: rule.key.to_owned(),
                    module: entry.module.to_owned(),
                    data: rule.data.to_owned(),
                    default: rule.default.to_string(),
                    enforcement: rule.enforcement.label(),
                    overridable: rule.enforcement.overridable(),
                    override_,
                    effective,
                });
            }
        }
        Ok(out)
    }

    /// Every retention rule with its override and what applies now.
    ///
    /// # Errors
    /// [`PrivacyAdminError::Forbidden`].
    pub async fn retention(&self, cx: &Ctx) -> AdminResult<Vec<RuleView>> {
        Self::admin(cx)?;
        let overrides = self.overrides().await?;
        self.rule_views(&overrides)
    }

    fn rule_view(
        &self,
        key: &str,
        overrides: &BTreeMap<String, OverrideView>,
    ) -> AdminResult<RuleView> {
        self.rule_views(overrides)?
            .into_iter()
            .find(|r| r.key == key)
            .ok_or(PrivacyAdminError::NotFound)
    }

    /// Sets (or replaces) the retention override of a sweeper rule.
    ///
    /// # Errors
    /// [`PrivacyAdminError::NotFound`] for an unknown rule; [`PrivacyAdminError::NotOverridable`]
    /// unless the sweeper enforces it; [`PrivacyAdminError::Invalid`] for days outside
    /// `1..=3650` or an empty reason; step-up.
    pub async fn set_override(
        &self,
        cx: &Ctx,
        rule: &str,
        days: u32,
        reason: &str,
    ) -> AdminResult<RuleView> {
        self.admin_step_up(cx)?;
        let found = self
            .registry()?
            .rule(rule)
            .ok_or(PrivacyAdminError::NotFound)?;
        if !found.enforcement.overridable() {
            return Err(PrivacyAdminError::NotOverridable);
        }
        if days == 0 || days > MAX_OVERRIDE_DAYS {
            return Err(PrivacyAdminError::invalid(
                "/days",
                format!("must be between 1 and {MAX_OVERRIDE_DAYS}"),
            ));
        }
        let reason = reason.trim();
        if reason.is_empty() || reason.chars().count() > 2_000 {
            return Err(PrivacyAdminError::invalid(
                "/reason",
                "must have 1 to 2000 characters",
            ));
        }
        let key = found.key;
        let mut tx = self.begin(cx).await?;
        sqlx::query(
            "INSERT INTO privacy.retention_override (rule, days, reason, set_by, set_at) \
             VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT (rule) DO UPDATE SET days = EXCLUDED.days, reason = EXCLUDED.reason, \
               set_by = EXCLUDED.set_by, set_at = EXCLUDED.set_at",
        )
        .bind(key)
        .bind(i32::try_from(days).map_err(|_| PrivacyAdminError::Internal)?)
        .bind(reason)
        .bind(cx.principal().user_id.as_uuid())
        .bind(cx.now())
        .execute(&mut *tx)
        .await?;
        audit::record(
            &mut tx,
            cx,
            AuditCategory::Security,
            "privacy.retention.override_set",
            None,
            json!({"rule": key, "days": days}),
        )
        .await?;
        tx.commit().await?;
        let overrides = self.overrides().await?;
        self.rule_view(key, &overrides)
    }

    /// Clears a rule's override, back to the default.
    ///
    /// # Errors
    /// [`PrivacyAdminError::NotFound`] for an unknown rule; step-up.
    pub async fn clear_override(&self, cx: &Ctx, rule: &str) -> AdminResult<RuleView> {
        self.admin_step_up(cx)?;
        let key = self
            .registry()?
            .rule(rule)
            .ok_or(PrivacyAdminError::NotFound)?
            .key;
        let mut tx = self.begin(cx).await?;
        let removed = sqlx::query("DELETE FROM privacy.retention_override WHERE rule = $1")
            .bind(key)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        audit::record(
            &mut tx,
            cx,
            AuditCategory::Security,
            "privacy.retention.override_clear",
            None,
            json!({"rule": key, "removed": removed}),
        )
        .await?;
        tx.commit().await?;
        let overrides = self.overrides().await?;
        self.rule_view(key, &overrides)
    }
}
