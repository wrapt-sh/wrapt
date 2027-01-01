//! Settings of plugins that are programs of their own, on both sides of the link.
//!
//! The server learns their settings while it runs ([`Settings::set_plugins`]) and stores their
//! values like all others. The plugin has no right to read the table: Wrapt delivers what it may
//! read ([`Settings::install`]), and its code reads typed values as a module of the server does.

use std::pin::Pin;
use std::sync::{Arc, PoisonError};

use serde_json::Value;
use wrapt_authz::require_admin;
use wrapt_core::Ctx;

use crate::snapshot::{Snapshot, SnapshotEntry};
use crate::{SettingPatch, SettingSpec, Settings, SettingsError, SettingsRegistry};

/// Asks Wrapt to change the setting `key` by a JSON Merge Patch, and gives the new value.
pub type ChangeSetting = Arc<
    dyn Fn(String, Value) -> Pin<Box<dyn Future<Output = Result<Value, SettingsError>> + Send>>
        + Send
        + Sync,
>;

impl Settings {
    /// The spec of `key`, of the server itself or of a plugin.
    pub(crate) fn spec(&self, key: &str) -> Option<SettingSpec> {
        match self.registry().get(key) {
            Some(own) => Some(own.clone()),
            None => self.plugins().get(key).cloned(),
        }
    }

    /// Every spec, sorted by key.
    pub(crate) fn specs(&self) -> Vec<SettingSpec> {
        let plugins = self.plugins();
        let mut all: Vec<SettingSpec> = self
            .registry()
            .iter()
            .chain(plugins.iter())
            .cloned()
            .collect();
        all.sort_by(|a, b| a.key().cmp(b.key()));
        all
    }

    fn plugins(&self) -> Arc<SettingsRegistry> {
        self.inner
            .plugins
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Sets the settings of the installed plugins, in place of those set before. `registry` holds
    /// no key of the server. Call [`reload`](Self::reload) to read the stored values of new keys;
    /// until then they have their defaults.
    pub fn set_plugins(&self, registry: SettingsRegistry) {
        let registry = Arc::new(registry);
        *self
            .inner
            .plugins
            .write()
            .unwrap_or_else(PoisonError::into_inner) = registry.clone();
        self.change_snapshot(|now| {
            now.entries
                .retain(|key, _| self.registry().get(key).is_some() || registry.get(key).is_some());
            for (key, default) in Snapshot::defaults(&registry).entries {
                now.entries.entry(key).or_insert(default);
            }
        });
    }

    /// Takes over the values that Wrapt delivered, by key; answers the keys that changed. A key
    /// that is not registered here is left out, and so is a value this program cannot read.
    pub fn install(&self, delivered: Vec<(String, Value)>) -> Vec<String> {
        let mut entries = Vec::new();
        for (key, value) in delivered {
            let Some(spec) = self.spec(&key) else {
                continue;
            };
            match spec.decode(&value) {
                Ok(decoded) => entries.push((
                    key,
                    SnapshotEntry {
                        decoded,
                        row: None,
                        invalid: false,
                    },
                )),
                Err(errors) => {
                    tracing::error!(%key, ?errors, "a delivered setting cannot be read here");
                }
            }
        }
        let changed = self.change_snapshot(|now| {
            let mut changed = Vec::new();
            for (key, entry) in entries {
                let same = now
                    .entries
                    .get(&key)
                    .is_some_and(|old| old.decoded.json() == entry.decoded.json());
                if !same {
                    changed.push(key.clone());
                    now.entries.insert(key, entry);
                }
            }
            changed
        });
        self.tell(&changed);
        changed
    }

    /// Changes a setting of the calling module's own by a JSON Merge Patch. It is for what the
    /// module must change itself, such as a person's name in a list when that person is erased. In
    /// the program of a plugin Wrapt writes it, which needs the key in `permissions.settings`.
    ///
    /// # Errors
    /// As [`update`](Self::update); [`SettingsError::Away`] when Wrapt does not answer a plugin.
    pub async fn change_own(&self, cx: &Ctx, key: &str, patch: Value) -> Result<(), SettingsError> {
        let Some(change) = &self.inner.config.change else {
            let patch = SettingPatch::Merge(patch);
            return self.update(cx, key, patch, None).await.map(drop);
        };
        require_admin(cx.principal())?;
        self.spec(key).ok_or(SettingsError::NotFound)?;
        let value = change(key.to_owned(), patch).await?;
        self.install(vec![(key.to_owned(), value)]);
        Ok(())
    }
}
