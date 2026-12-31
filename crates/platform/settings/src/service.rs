//! Database-exact admin views and atomic setting changes (KR11 D8–D10).

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use sqlx::types::Json;
use wrapt_authz::{is_system, require_admin, require_step_up};
use wrapt_core::actor::Actor;
use wrapt_core::{Ctx, Timestamp, Version};
use wrapt_db::Tx;
use wrapt_events::audit::{self, AuditCategory, AuditDraft, AuditOutcome};

use crate::snapshot::{SnapshotEntry, StoredSetting};
use crate::{Gate, SCHEMA, SettingKind, SettingSpec, Settings, SettingsError, merge_patch};

/// The keys the owning service may write through [`Settings::write_guarded`].
pub const GUARDED_WRITE_KEYS: &[&str] = &[
    "projects.isolation",
    "system.mail_delivery",
    "threads.local_runner",
    "threads.local_runner_status",
    "threads.lima_runner",
    "threads.lima_runner_status",
];

/// Proof that the caller is the owning service of a guarded key. It can be made only for a key in
/// [`GUARDED_WRITE_KEYS`], so the generic settings API and any other key cannot use it.
#[derive(Debug, Clone, Copy)]
pub struct GuardedWrite {
    key: &'static str,
}

impl GuardedWrite {
    /// The token for `key`, or `None` unless `key` is in [`GUARDED_WRITE_KEYS`].
    #[must_use]
    pub fn for_key(key: &str) -> Option<Self> {
        GUARDED_WRITE_KEYS
            .iter()
            .find(|k| **k == key)
            .map(|key| Self { key })
    }

    /// The guarded key this token writes.
    #[must_use]
    pub const fn key(&self) -> &'static str {
        self.key
    }
}

/// An admin patch of a setting's stored override.
#[derive(Debug, Clone, PartialEq)]
pub enum SettingPatch {
    /// Store SQL NULL, making the registered default effective.
    Reset,
    /// Apply RFC 7396 to the current effective value, then decode and normalize it.
    Merge(Value),
}

/// A registered setting's metadata and exact current database state.
#[derive(Debug, Clone, PartialEq)]
pub struct SettingView {
    /// Full registered key name.
    pub key: String,
    /// Owning module (or `system` for platform keys).
    pub owner: String,
    /// Description shown to administrators.
    pub description: String,
    /// Ordinary value or principal-evaluated gate.
    pub kind: SettingKind,
    /// Whether bootstrap excludes this key.
    pub admin_only: bool,
    /// JSON Schema for the setting's value type.
    pub schema: Value,
    /// Registered default as JSON.
    pub default: Value,
    /// Stored JSON, or `None` when SQL NULL or no row makes the default apply.
    pub value: Option<Value>,
    /// Normalized effective JSON, using the default for an invalid override.
    pub effective: Value,
    /// Whether a stored override was ignored because decoding or validation failed.
    pub invalid: bool,
    /// Persisted version, or [`Version::INITIAL`] before the first change.
    pub version: Version,
    /// Last update time, absent for a never-set key.
    pub updated_at: Option<Timestamp>,
    /// Actor of the last change, absent before the first change.
    pub updated_by: Option<Actor>,
}

impl SettingView {
    fn new(spec: &SettingSpec, row: Option<StoredSetting>) -> Self {
        let entry = row.map_or_else(
            || SnapshotEntry::default(spec),
            |row| SnapshotEntry::stored(spec, row),
        );
        Self {
            key: spec.key().to_owned(),
            owner: spec.owner().to_owned(),
            description: spec.description().to_owned(),
            kind: spec.kind(),
            admin_only: spec.admin_only(),
            schema: spec.schema().clone(),
            default: spec.default_json().clone(),
            value: entry.row.as_ref().and_then(|row| row.value.clone()),
            effective: entry.decoded.json().clone(),
            invalid: entry.invalid,
            version: entry.version(),
            updated_at: entry.row.as_ref().map(|row| row.updated_at),
            updated_by: entry
                .row
                .and_then(|row| row.updated_by.map(|actor| actor.0)),
        }
    }
}

impl Settings {
    /// Deletes the stored values of a purged plugin. `module` is the first part of its keys.
    /// Idempotent.
    ///
    /// # Errors
    /// Database failures.
    pub async fn purge_module(&self, cx: &Ctx, module: &str) -> Result<(), SettingsError> {
        let mut tx = Tx::begin(&self.inner.db, SCHEMA, cx).await?;
        sqlx::query("DELETE FROM settings.value WHERE starts_with(key, $1)")
            .bind(format!("{module}."))
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Lists every registered key sorted by name, reading current database state.
    ///
    /// # Errors
    /// [`SettingsError::Authz`] unless the caller is an administrator; database failures.
    pub async fn list(&self, cx: &Ctx) -> Result<Vec<SettingView>, SettingsError> {
        require_admin(cx.principal())?;
        let rows = self.read_rows(cx).await?;
        let mut rows: BTreeMap<_, _> = rows.into_iter().map(|row| (row.key.clone(), row)).collect();
        Ok(self
            .registry()
            .iter()
            .map(|spec| SettingView::new(spec, rows.remove(spec.key())))
            .collect())
    }

    /// Reads a registered key's exact database view, independent of the cache.
    ///
    /// # Errors
    /// [`SettingsError::Authz`], [`SettingsError::NotFound`] or a database failure.
    pub async fn view(&self, cx: &Ctx, key: &str) -> Result<SettingView, SettingsError> {
        require_admin(cx.principal())?;
        let spec = self.registry().get(key).ok_or(SettingsError::NotFound)?;
        let mut tx = Tx::begin(&self.inner.db, SCHEMA, cx).await?;
        let row = sqlx::query_as!(StoredSetting,
            r#"SELECT key, value, version AS "version: Version", updated_by AS "updated_by: Json<Actor>", updated_at FROM settings.value WHERE key = $1"#,
            key
        ).fetch_optional(&mut *tx).await?;
        tx.commit().await?;
        Ok(SettingView::new(spec, row))
    }

    /// Locks and changes a setting, audits and notifies in the same transaction,
    /// then reloads this process's cache before returning.
    ///
    /// The caller must be an administrator with recent session authentication;
    /// the system principal is exempt from step-up. Identical stored values are
    /// a no-op, including a reset of a key that has never been set.
    ///
    /// # Errors
    /// [`SettingsError::Authz`], [`SettingsError::NotFound`], [`SettingsError::Guarded`],
    /// [`SettingsError::VersionConflict`], [`SettingsError::Validation`], database
    /// or audit failures. A failed reload after the commit is logged, not returned: the
    /// write succeeded and the refresher installs it within one poll interval.
    pub async fn update(
        &self,
        cx: &Ctx,
        key: &str,
        patch: SettingPatch,
        expected: Option<Version>,
    ) -> Result<SettingView, SettingsError> {
        require_admin(cx.principal())?;
        if !is_system(cx.principal()) {
            require_step_up(cx.principal(), cx.now())?;
        }
        let spec = self.registry().get(key).ok_or(SettingsError::NotFound)?;
        if spec.guarded() {
            return Err(SettingsError::Guarded(key.to_owned()));
        }
        self.apply(cx, spec, patch, expected).await
    }

    /// Writes a project-scoped override (`project` given). Not available yet: the primary key
    /// stays `(key)` until the contract step (ADR-0112, PJ8), so no override row can be stored.
    /// Reads fall back to the workspace value.
    ///
    /// # Errors
    /// [`SettingsError::Authz`], [`SettingsError::NotFound`], and always
    /// [`SettingsError::ProjectOverridesUnavailable`] otherwise.
    pub async fn update_in_project(
        &self,
        cx: &Ctx,
        key: &str,
        _project: uuid::Uuid,
        _patch: SettingPatch,
    ) -> Result<SettingView, SettingsError> {
        require_admin(cx.principal())?;
        let spec = self.registry().get(key).ok_or(SettingsError::NotFound)?;
        if spec.guarded() {
            return Err(SettingsError::Guarded(key.to_owned()));
        }
        Err(SettingsError::ProjectOverridesUnavailable)
    }

    /// Writes a guarded key's value; only the owning service calls it, with the key's
    /// [`GuardedWrite`] token. Same checks, audit, notification and reload as
    /// [`update`](Self::update); there is no reset.
    ///
    /// # Errors
    /// As [`update`](Self::update); [`SettingsError::NotFound`] when the key is not registered
    /// as guarded.
    pub async fn write_guarded(
        &self,
        cx: &Ctx,
        token: GuardedWrite,
        value: Value,
    ) -> Result<SettingView, SettingsError> {
        self.write_guarded_checked(cx, token, value, None).await
    }

    /// [`write_guarded`](Self::write_guarded) with an optimistic version check: when `expected`
    /// is given and is not the stored version, nothing is written and the answer is
    /// [`SettingsError::VersionConflict`] with the current view.
    ///
    /// # Errors
    /// As [`write_guarded`](Self::write_guarded); [`SettingsError::VersionConflict`].
    pub async fn write_guarded_checked(
        &self,
        cx: &Ctx,
        token: GuardedWrite,
        value: Value,
        expected: Option<Version>,
    ) -> Result<SettingView, SettingsError> {
        require_admin(cx.principal())?;
        if !is_system(cx.principal()) {
            require_step_up(cx.principal(), cx.now())?;
        }
        let spec = self
            .registry()
            .get(token.key)
            .filter(|spec| spec.guarded())
            .ok_or(SettingsError::NotFound)?;
        self.apply(cx, spec, SettingPatch::Merge(value), expected)
            .await
    }

    async fn apply(
        &self,
        cx: &Ctx,
        spec: &SettingSpec,
        patch: SettingPatch,
        expected: Option<Version>,
    ) -> Result<SettingView, SettingsError> {
        let key = spec.key();
        let mut tx = Tx::begin(&self.inner.db, SCHEMA, cx).await?;
        let now = cx.now();
        let inserted = sqlx::query_scalar!(
            "INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ($1, NULL, 1, NULL, $2) ON CONFLICT (key) DO NOTHING RETURNING key",
            key, now
        ).fetch_optional(&mut *tx).await?.is_some();
        let row = sqlx::query_as!(StoredSetting,
            r#"SELECT key, value, version AS "version: Version", updated_by AS "updated_by: Json<Actor>", updated_at FROM settings.value WHERE key = $1 FOR UPDATE"#,
            key
        ).fetch_one(&mut *tx).await?;
        let current = SettingView::new(spec, (!inserted).then(|| row.clone()));
        if expected.is_some_and(|expected| expected != row.version) {
            return Err(SettingsError::VersionConflict {
                current: Box::new(current),
            });
        }
        let reset = matches!(patch, SettingPatch::Reset);
        let value = match patch {
            SettingPatch::Reset => None,
            SettingPatch::Merge(patch) => {
                let merged = merge_patch(&current.effective, &patch);
                Some(
                    spec.decode(&merged)
                        .map_err(SettingsError::Validation)?
                        .json()
                        .clone(),
                )
            }
        };
        if value == row.value {
            // Also rolls back a provisional INSERT for a never-set key.
            tx.rollback().await?;
            return Ok(current);
        }
        let actor = Json(cx.actor().clone());
        let updated = sqlx::query_as!(StoredSetting,
            r#"UPDATE settings.value SET value = $2, version = version + 1, updated_by = $3, updated_at = $4 WHERE key = $1 RETURNING key, value, version AS "version: Version", updated_by AS "updated_by: Json<Actor>", updated_at"#,
            key, value, actor as _, now
        ).fetch_one(&mut *tx).await?;
        let updated = SettingView::new(spec, Some(updated));
        let action = if reset {
            "settings.value.reset"
        } else {
            "settings.value.updated"
        };
        let mut draft = AuditDraft::new(AuditCategory::Security, action, AuditOutcome::Success)
            .details(audit_details(&current, &updated));
        draft.request_id = Some(cx.request_id());
        audit::record(&mut tx, draft).await?;
        sqlx::query!("SELECT pg_notify($1, $2)", &self.inner.config.channel, key)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        // The change is committed: a failed local reload must not report the write as
        // failed (a retry would then conflict). The refresher installs it within one poll.
        if let Err(error) = self.reload().await {
            tracing::warn!(%error, key, "settings reload after a committed update failed");
        }
        Ok(updated)
    }

    pub(crate) async fn read_rows(&self, cx: &Ctx) -> Result<Vec<StoredSetting>, SettingsError> {
        let mut tx = Tx::begin(&self.inner.db, SCHEMA, cx).await?;
        let rows = sqlx::query_as!(StoredSetting,
            r#"SELECT key, value, version AS "version: Version", updated_by AS "updated_by: Json<Actor>", updated_at FROM settings.value WHERE project_id IS NULL"#
        ).fetch_all(&mut *tx).await?;
        tx.commit().await?;
        Ok(rows)
    }
}

fn audit_details(old: &SettingView, new: &SettingView) -> Value {
    let fields: Vec<_> = match (old.effective.as_object(), new.effective.as_object()) {
        (Some(old), Some(new)) => old
            .keys()
            .chain(new.keys())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter(|key| old.get(*key) != new.get(*key))
            .cloned()
            .collect(),
        _ => vec!["value".to_owned()],
    };
    let mut details = json!({"key": new.key, "version": new.version, "previous_version": old.version, "fields": fields});
    let summary = match new.kind {
        SettingKind::Gate => serde_json::from_value::<Gate>(new.effective.clone()).ok()
            .map(|gate| json!({"all":gate.all,"percentage":gate.percentage,"users":gate.users.len(),"groups":gate.groups.len()})),
        SettingKind::Value => (new.effective.is_boolean() || new.effective.is_number()).then(|| new.effective.clone()),
    };
    if let Some(summary) = summary {
        details["summary"] = summary;
    }
    details
}
