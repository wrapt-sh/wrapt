//! Decoded snapshots and monotone installation (KR11 D6–D7).

use std::collections::BTreeMap;

use serde_json::Value;
use sqlx::types::Json;
use wrapt_core::actor::Actor;
use wrapt_core::{Timestamp, Version};

use crate::{Decoded, SettingSpec, SettingsRegistry};

/// The cached effective state exposed to the composition root.
#[derive(Debug, Clone, PartialEq)]
pub struct CachedEntry {
    /// Normalized effective JSON, falling back to the registered default.
    pub effective: Value,
    /// Persisted version, or [`Version::INITIAL`] for a key never changed.
    pub version: Version,
    /// The stored row's update time; absent before the first write.
    pub updated_at: Option<Timestamp>,
    /// Whether an invalid stored override was ignored.
    pub invalid: bool,
}

#[derive(Clone)]
pub(crate) struct StoredSetting {
    pub key: String,
    pub value: Option<Value>,
    pub version: Version,
    pub updated_by: Option<Json<Actor>>,
    pub updated_at: Timestamp,
}

#[derive(Clone)]
pub(crate) struct SnapshotEntry {
    pub decoded: Decoded,
    pub row: Option<StoredSetting>,
    pub invalid: bool,
}

impl SnapshotEntry {
    pub fn default(spec: &SettingSpec) -> Self {
        // SettingsRegistry::build has already checked every default with this decoder.
        let decoded = spec
            .decode(spec.default_json())
            .unwrap_or_else(|_| unreachable!("the registry validated the setting default"));
        Self {
            decoded,
            row: None,
            invalid: false,
        }
    }

    pub fn stored(spec: &SettingSpec, row: StoredSetting) -> Self {
        let mut entry = Self::default(spec);
        if let Some(value) = &row.value {
            match spec.decode(value) {
                Ok(decoded) => entry.decoded = decoded,
                Err(_) => entry.invalid = true,
            }
        }
        entry.row = Some(row);
        entry
    }

    pub fn version(&self) -> Version {
        self.row
            .as_ref()
            .map_or(Version::INITIAL, |row| row.version)
    }

    pub fn cached(&self) -> CachedEntry {
        CachedEntry {
            effective: self.decoded.json().clone(),
            version: self.version(),
            updated_at: self.row.as_ref().map(|row| row.updated_at),
            invalid: self.invalid,
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct Snapshot {
    pub entries: BTreeMap<String, SnapshotEntry>,
}

impl Snapshot {
    pub fn defaults(registry: &SettingsRegistry) -> Self {
        Self {
            entries: registry
                .iter()
                .map(|spec| (spec.key().to_owned(), SnapshotEntry::default(spec)))
                .collect(),
        }
    }

    /// Only persisted versions advance an installed row. Synthetic defaults have
    /// no stored version, so a first version-1 row may supply its metadata without
    /// raising the public version (and without calling change hooks).
    pub fn install(&mut self, incoming: Self) -> Vec<String> {
        let mut changed = Vec::new();
        for (key, entry) in incoming.entries {
            let Some(current) = self.entries.get(&key) else {
                continue;
            };
            let Some(row) = &entry.row else {
                continue;
            };
            if current
                .row
                .as_ref()
                .is_some_and(|old| row.version <= old.version)
            {
                continue;
            }
            if row.version > current.version() {
                changed.push(key.clone());
            }
            self.entries.insert(key, entry);
        }
        changed
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use crate::{SettingKey, SettingsRegistry};
    use serde_json::json;

    const ONE: SettingKey<u32> = SettingKey::new("tasks.one", || 10);
    const TWO: SettingKey<u32> = SettingKey::new("tasks.two", || 20);

    fn incoming(registry: &SettingsRegistry, key: &str, value: u32, version: i64) -> Snapshot {
        let spec = registry.get(key).expect("spec");
        let row = StoredSetting {
            key: key.into(),
            value: Some(json!(value)),
            version: Version::try_from(version).expect("positive version"),
            updated_by: None,
            updated_at: "2026-10-24T12:00:00Z".parse().expect("fixed timestamp"),
        };
        Snapshot {
            entries: [(key.into(), SnapshotEntry::stored(spec, row))]
                .into_iter()
                .collect(),
        }
    }

    #[test]
    fn installing_older_or_equal_rows_is_refused_key_by_key() {
        let registry = SettingsRegistry::build(vec![
            ("tasks".into(), ONE.spec().build()),
            ("tasks".into(), TWO.spec().build()),
        ])
        .expect("registry");
        let mut snapshot = Snapshot::defaults(&registry);
        assert_eq!(
            snapshot.install(incoming(&registry, ONE.name(), 30, 3)),
            [ONE.name()]
        );
        assert_eq!(
            snapshot.install(incoming(&registry, TWO.name(), 40, 2)),
            [TWO.name()]
        );
        let mut stale = incoming(&registry, ONE.name(), 99, 2);
        stale
            .entries
            .extend(incoming(&registry, TWO.name(), 50, 3).entries);
        assert_eq!(snapshot.install(stale), [TWO.name()]);
        assert!(
            snapshot
                .install(incoming(&registry, ONE.name(), 88, 3))
                .is_empty()
        );
        assert_eq!(snapshot.entries[ONE.name()].decoded.json(), &json!(30));
        assert_eq!(snapshot.entries[TWO.name()].decoded.json(), &json!(50));
        assert!(snapshot.install(Snapshot::defaults(&registry)).is_empty());
        assert_eq!(snapshot.entries[ONE.name()].version().get(), 3);
        assert_eq!(snapshot.entries[TWO.name()].version().get(), 3);
    }
}
