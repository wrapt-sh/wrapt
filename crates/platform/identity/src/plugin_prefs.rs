//! A person's preferences for plugin screens (PL2, ADR-0115): `identity.plugin_prefs`, keyed by
//! the caller, the plugin id and a key. The caller's own rows only: the user is always the
//! context's principal, never a parameter. Whether the plugin exists is the plugins service's
//! question, not identity's.

use serde::Serialize;
use sqlx::{query, query_as, types::Json};
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use crate::{Identity, IdentityError, SCHEMA};

/// The most a value may serialize to, in bytes.
pub const PLUGIN_PREF_VALUE_MAX: usize = 16 * 1024;
/// The longest key, in characters.
pub const PLUGIN_PREF_KEY_MAX: usize = 64;

/// One stored preference.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PluginPref {
    /// The key: 1 to 64 characters of `[a-z0-9_.-]`.
    pub key: String,
    /// The JSON value.
    pub value: serde_json::Value,
    /// When it was last written.
    pub updated_at: Timestamp,
}

type Row = (String, Json<serde_json::Value>, Timestamp);

fn pref((key, value, updated_at): Row) -> PluginPref {
    PluginPref {
        key,
        value: value.0,
        updated_at,
    }
}

fn valid_key(key: &str) -> bool {
    (1..=PLUGIN_PREF_KEY_MAX).contains(&key.len())
        && key.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
        })
}

impl Identity {
    /// The caller's preferences for `plugin_id`, by key.
    ///
    /// # Errors
    /// A database failure.
    pub async fn plugin_prefs_list(
        &self,
        cx: &Ctx,
        plugin_id: &str,
    ) -> Result<Vec<PluginPref>, IdentityError> {
        let mut tx = Tx::begin(self.db(), SCHEMA, cx).await?;
        let rows: Vec<Row> = query_as(
            "SELECT key, value, updated_at FROM identity.plugin_prefs \
             WHERE user_id = $1 AND plugin_id = $2 ORDER BY key",
        )
        .bind(cx.principal().user_id.as_uuid())
        .bind(plugin_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(wrapt_db::DbError::from)?;
        tx.rollback().await?;
        Ok(rows.into_iter().map(pref).collect())
    }

    /// Writes the caller's preference `key` for `plugin_id`, replacing any earlier value.
    ///
    /// # Errors
    /// [`IdentityError::Invalid`] for a key outside `[a-z0-9_.-]{1,64}` or a value that
    /// serializes to more than 16 KiB; a database failure.
    pub async fn plugin_pref_put(
        &self,
        cx: &Ctx,
        plugin_id: &str,
        key: &str,
        value: serde_json::Value,
    ) -> Result<PluginPref, IdentityError> {
        if !valid_key(key) {
            return Err(IdentityError::Invalid(
                "a preference key is 1 to 64 characters of a-z, 0-9, underscore, dot and hyphen",
            ));
        }
        let size = serde_json::to_vec(&value).map_or(usize::MAX, |v| v.len());
        if size > PLUGIN_PREF_VALUE_MAX {
            return Err(IdentityError::Invalid(
                "a preference value is at most 16 KiB",
            ));
        }
        let mut tx = Tx::begin(self.db(), SCHEMA, cx).await?;
        let row: Row = query_as(
            "INSERT INTO identity.plugin_prefs (user_id, plugin_id, key, value, updated_at) \
             VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT (user_id, plugin_id, key) \
             DO UPDATE SET value = EXCLUDED.value, updated_at = EXCLUDED.updated_at \
             RETURNING key, value, updated_at",
        )
        .bind(cx.principal().user_id.as_uuid())
        .bind(plugin_id)
        .bind(key)
        .bind(Json(value))
        .bind(cx.now())
        .fetch_one(&mut *tx)
        .await
        .map_err(wrapt_db::DbError::from)?;
        tx.commit().await?;
        Ok(pref(row))
    }

    /// Deletes the caller's preference `key` for `plugin_id`; `false` when there was none.
    ///
    /// # Errors
    /// A database failure.
    pub async fn plugin_pref_delete(
        &self,
        cx: &Ctx,
        plugin_id: &str,
        key: &str,
    ) -> Result<bool, IdentityError> {
        let mut tx = Tx::begin(self.db(), SCHEMA, cx).await?;
        let n = query(
            "DELETE FROM identity.plugin_prefs WHERE user_id = $1 AND plugin_id = $2 AND key = $3",
        )
        .bind(cx.principal().user_id.as_uuid())
        .bind(plugin_id)
        .bind(key)
        .execute(&mut *tx)
        .await
        .map_err(wrapt_db::DbError::from)?
        .rows_affected();
        tx.commit().await?;
        Ok(n > 0)
    }
}
