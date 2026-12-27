//! Channel rule sets (plan DT5 D4): the active set (the built-in version 1 when none is saved),
//! the version history and saving a new version.

use sqlx::postgres::PgConnection;
use sqlx::{Row, types::Json};
use wrapt_analytics_api::{ChannelRule, ChannelRuleSet};
use wrapt_authz::Action;
use wrapt_core::{Ctx, Version};
use wrapt_events::audit::{self, AuditCategory, AuditDraft, AuditOutcome};
use wrapt_web_api::{
    ChannelRuleVersion, ChannelRuleVersions, ChannelRules, SaveChannelRules, WebError,
};

use crate::service::{Service, check_version, invalid, unavailable};

/// The most saved versions the history lists (the built-in default comes on top of them).
const HISTORY: i64 = 49;

fn default_rules() -> ChannelRules {
    ChannelRules {
        version: 1,
        is_default: true,
        rules: ChannelRuleSet::default_v1().rules,
        created_at: None,
        created_by: None,
    }
}

fn saved(row: &sqlx::postgres::PgRow) -> Result<ChannelRules, WebError> {
    let version: i32 = row.try_get("version").map_err(unavailable)?;
    let rules: Json<Vec<ChannelRule>> = row.try_get("rules").map_err(unavailable)?;
    Ok(ChannelRules {
        version: u32::try_from(version).map_err(unavailable)?,
        is_default: false,
        rules: rules.0,
        created_at: Some(row.try_get("created_at").map_err(unavailable)?),
        created_by: Some(row.try_get("created_by").map_err(unavailable)?),
    })
}

/// The active version number (1 when the property has no saved set).
async fn active_version(conn: &mut PgConnection, property: i16) -> Result<u32, WebError> {
    let v: Option<i32> =
        sqlx::query_scalar("SELECT version FROM web.channel_rules_active WHERE property_id = $1")
            .bind(property)
            .fetch_optional(&mut *conn)
            .await
            .map_err(unavailable)?;
    v.map_or(Ok(1), |v| u32::try_from(v).map_err(unavailable))
}

async fn load(
    conn: &mut PgConnection,
    property: i16,
    version: u32,
) -> Result<ChannelRules, WebError> {
    if version == 1 {
        return Ok(default_rules());
    }
    let row = sqlx::query(
        "SELECT version, rules, created_at, created_by FROM web.channel_rule_set \
         WHERE property_id = $1 AND version = $2",
    )
    .bind(property)
    .bind(i32::try_from(version).map_err(unavailable)?)
    .fetch_optional(&mut *conn)
    .await
    .map_err(unavailable)?
    .ok_or(WebError::Internal)?;
    saved(&row)
}

/// The property's active rule set: the saved active version, else the built-in version 1.
pub(crate) async fn active_set(
    conn: &mut PgConnection,
    property: i16,
) -> Result<ChannelRuleSet, WebError> {
    let version = active_version(conn, property).await?;
    let rules = load(conn, property, version).await?;
    Ok(ChannelRuleSet {
        version: rules.version,
        rules: rules.rules,
    })
}

fn etag(version: u32) -> Result<Version, WebError> {
    Version::try_from(i64::from(version)).map_err(unavailable)
}

impl Service {
    /// The property's active channel rule set.
    ///
    /// # Errors
    /// Disabled, not found, forbidden or a store failure.
    pub async fn channel_rules(&self, cx: &Ctx, property: &str) -> Result<ChannelRules, WebError> {
        self.gate(cx, Action::Read)?;
        let prop = self.property(cx, property).await?;
        let mut tx = self.begin(cx).await?;
        let active = active_version(&mut tx, prop.id).await?;
        load(&mut tx, prop.id, active).await
    }

    /// The saved versions, newest first, then the built-in default.
    ///
    /// # Errors
    /// Disabled, not found, forbidden or a store failure.
    pub async fn channel_rule_versions(
        &self,
        cx: &Ctx,
        property: &str,
    ) -> Result<ChannelRuleVersions, WebError> {
        self.gate(cx, Action::Read)?;
        let prop = self.property(cx, property).await?;
        let mut tx = self.begin(cx).await?;
        let active = active_version(&mut tx, prop.id).await?;
        let rows = sqlx::query(
            "SELECT version, rules, created_at, created_by FROM web.channel_rule_set \
             WHERE property_id = $1 ORDER BY version DESC LIMIT $2",
        )
        .bind(prop.id)
        .bind(HISTORY)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let mut items = Vec::with_capacity(rows.len() + 1);
        for row in &rows {
            let rules = saved(row)?;
            items.push(ChannelRuleVersion {
                active: rules.version == active,
                rules,
            });
        }
        items.push(ChannelRuleVersion {
            active: active == 1,
            rules: default_rules(),
        });
        Ok(ChannelRuleVersions { items })
    }

    /// Saves the rules as the next version and activates it.
    ///
    /// # Errors
    /// Validation failures (pointers under `/rules`), a stale version, forbidden for members,
    /// agent principals, not found or a store failure.
    pub async fn save_channel_rules(
        &self,
        cx: &Ctx,
        property: &str,
        body: SaveChannelRules,
        expected: Option<Version>,
    ) -> Result<ChannelRules, WebError> {
        self.gate(cx, Action::Admin)?;
        let set = ChannelRuleSet {
            version: 0,
            rules: body.rules,
        };
        set.validate().map_err(invalid)?;
        let prop = self.property_w(cx, property).await?;
        let mut tx = self.begin_write(cx).await?;
        // One saver per property at a time: the version check and the next number are read
        // under this lock.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext('web.channel_rules'), $1::int)")
            .bind(i32::from(prop.id))
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
        let active = active_version(&mut tx, prop.id).await?;
        check_version(expected, etag(active)?)?;
        let latest: i32 = sqlx::query_scalar(
            "SELECT coalesce(max(version), 1) FROM web.channel_rule_set WHERE property_id = $1",
        )
        .bind(prop.id)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        let next = latest.max(1) + 1;
        let now = cx.now();
        let user = cx.actor().user_id().as_uuid();
        let via = serde_json::to_value(cx.actor()).map_err(unavailable)?;
        sqlx::query(
            "INSERT INTO web.channel_rule_set (property_id, version, rules, created_at, \
             created_by, created_via) VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(prop.id)
        .bind(next)
        .bind(Json(&set.rules))
        .bind(now)
        .bind(user)
        .bind(&via)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        sqlx::query(
            "INSERT INTO web.channel_rules_active (property_id, version, updated_at, updated_by, \
             updated_via) VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT (property_id) DO UPDATE SET version = EXCLUDED.version, \
             updated_at = EXCLUDED.updated_at, updated_by = EXCLUDED.updated_by, \
             updated_via = EXCLUDED.updated_via",
        )
        .bind(prop.id)
        .bind(next)
        .bind(now)
        .bind(user)
        .bind(&via)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        audit::record(
            &mut tx,
            AuditDraft::new(
                AuditCategory::Security,
                "web.channel_rules.saved",
                AuditOutcome::Success,
            )
            .details(serde_json::json!({
                "property_id": prop.id,
                "version": next,
                "previous_version": active,
                "rules": set.rules.len(),
            })),
        )
        .await
        .map_err(unavailable)?;
        let saved = load(&mut tx, prop.id, u32::try_from(next).map_err(unavailable)?).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(saved)
    }
}

/// The `ETag` version of a rule set.
pub(crate) fn rules_version(rules: &ChannelRules) -> Result<Version, WebError> {
    etag(rules.version)
}
