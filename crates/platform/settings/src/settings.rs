//! Shared settings handle and synchronous snapshot reads (KR11 D6, D16).

use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use serde_json::{Map, Value};
use wrapt_core::Version;
use wrapt_core::principal::Principal;
use wrapt_core::time::Clock;
use wrapt_db::Db;

use crate::plugins::ChangeSetting;
use crate::snapshot::Snapshot;
use crate::{
    CachedEntry, Gate, SettingKey, SettingKind, SettingValue, SettingsError, SettingsRegistry,
};

/// Test-only asynchronous pause between a reload's read and install.
///
/// The future runs while the reload mutex is held. Production configurations
/// should leave [`SettingsConfig::before_install`] unset.
#[doc(hidden)]
pub type ReloadPause = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// A synchronous callback observing installed keys in version order.
pub type ChangeHook = Arc<dyn Fn(&Settings, &[String]) + Send + Sync>;

/// Notification channel and polling interval for a settings process.
#[derive(Clone)]
pub struct SettingsConfig {
    /// Poll interval, default 30 seconds; values below 1 ms are treated as 1 ms.
    pub refresh_interval: Duration,
    /// PostgreSQL notification channel, default `harness_settings`.
    pub channel: String,
    /// Reading a key that is not registered ends the request instead of giving the default. For a
    /// plugin, whose missing key would otherwise look like a setting that is off.
    pub strict: bool,
    /// How [`Settings::change_own`] changes a value where this process may not write the table.
    pub change: Option<ChangeSetting>,
    /// Test-only pause after reading rows and before installing them.
    ///
    /// Leave unset in production. This is a deterministic concurrency-test seam.
    #[doc(hidden)]
    pub before_install: Option<ReloadPause>,
    /// Test-only callback after LISTEN and its reload attempt, before resetting
    /// the poll timer. Leave unset in production.
    #[doc(hidden)]
    pub after_listen: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Default for SettingsConfig {
    fn default() -> Self {
        Self {
            refresh_interval: Duration::from_secs(30),
            channel: "harness_settings".into(),
            strict: false,
            change: None,
            before_install: None,
            after_listen: None,
        }
    }
}

#[derive(Default)]
pub(crate) struct Warnings {
    pub invalid: BTreeSet<(String, Version)>,
    pub unknown: BTreeSet<String>,
    unregistered: BTreeSet<String>,
}

pub(crate) struct Inner {
    pub db: Db,
    pub clock: Arc<dyn Clock>,
    pub registry: SettingsRegistry,
    /// The settings of installed plugins that are programs of their own.
    pub plugins: RwLock<Arc<SettingsRegistry>>,
    pub config: SettingsConfig,
    pub snapshot: RwLock<Arc<Snapshot>>,
    pub reload: tokio::sync::Mutex<()>,
    pub hooks: Mutex<Vec<ChangeHook>>,
    pub warnings: Mutex<Warnings>,
}

/// Runtime settings backed by a shared, decoded in-memory snapshot.
///
/// Cloning shares the registry, cache, reload mutex and change hooks. Reads do no IO.
#[derive(Clone)]
pub struct Settings {
    pub(crate) inner: Arc<Inner>,
}

/// The client-visible values and enabled feature keys for one principal.
#[derive(Debug, Clone, PartialEq)]
pub struct ClientView {
    /// Effective JSON of client-visible ordinary values, keyed by full key name.
    pub settings: Map<String, Value>,
    /// Sorted full key names of client-visible gates that are on for the caller.
    pub features: Vec<String>,
}

impl Settings {
    /// Constructs the snapshot entirely from registered defaults at version 1.
    ///
    /// Performs no IO. Call [`load`](Self::load) before serving requests.
    #[must_use]
    pub fn new(
        db: Db,
        clock: Arc<dyn Clock>,
        registry: SettingsRegistry,
        config: SettingsConfig,
    ) -> Self {
        let snapshot = Snapshot::defaults(&registry);
        Self {
            inner: Arc::new(Inner {
                db,
                clock,
                registry,
                plugins: RwLock::default(),
                config,
                snapshot: RwLock::new(Arc::new(snapshot)),
                reload: tokio::sync::Mutex::new(()),
                hooks: Mutex::new(Vec::new()),
                warnings: Mutex::new(Warnings::default()),
            }),
        }
    }

    /// The validated registry owned by this process.
    #[must_use]
    pub fn registry(&self) -> &SettingsRegistry {
        &self.inner.registry
    }

    /// Loads persisted overrides through [`reload`](Self::reload).
    ///
    /// # Errors
    /// A database read or transaction failure.
    pub async fn load(&self) -> Result<(), SettingsError> {
        self.reload().await.map(|_| ())
    }

    /// Returns a cloned typed effective value without IO or an await.
    ///
    /// A forgotten registration logs once and returns the handle's own default.
    ///
    /// # Panics
    /// In debug builds, an unregistered key or a mismatched handle type fails an assertion.
    #[must_use]
    pub fn get<T: SettingValue>(&self, key: &SettingKey<T>) -> T {
        let snapshot = self.snapshot();
        if let Some(value) = snapshot
            .entries
            .get(key.name())
            .and_then(|entry| entry.decoded.downcast::<T>())
        {
            return value.clone();
        }
        if self
            .inner
            .warnings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .unregistered
            .insert(key.name().into())
        {
            tracing::error!(
                key = key.name(),
                "setting key is not registered with its handle type"
            );
        }
        self.refuse_unregistered(key.name());
        debug_assert!(
            false,
            "setting key {} is not registered with its handle type",
            key.name()
        );
        key.default_value()
    }

    /// The effective value for `project`: a project override when one exists, else the workspace
    /// value. Until the contract step (ADR-0112) no override rows exist, so this is exactly
    /// [`get`](Self::get) for every project.
    #[must_use]
    pub fn get_in_project<T: SettingValue>(
        &self,
        key: &SettingKey<T>,
        _project: Option<uuid::Uuid>,
    ) -> T {
        self.get(key)
    }

    /// Evaluates the cached gate for the principal's accountable user and groups.
    #[must_use]
    pub fn is_on(&self, key: &SettingKey<Gate>, principal: &Principal) -> bool {
        self.get(key).is_on(key.name(), principal)
    }

    /// Selects client-visible ordinary values and enabled gates from one snapshot.
    #[must_use]
    pub fn client_view(&self, principal: &Principal) -> ClientView {
        let snapshot = self.snapshot();
        let mut view = ClientView {
            settings: Map::new(),
            features: Vec::new(),
        };
        for spec in self.specs().iter().filter(|spec| !spec.admin_only()) {
            let Some(entry) = snapshot.entries.get(spec.key()) else {
                continue;
            };
            match spec.kind() {
                SettingKind::Value => {
                    view.settings
                        .insert(spec.key().to_owned(), entry.decoded.json().clone());
                }
                SettingKind::Gate => {
                    if entry
                        .decoded
                        .downcast::<Gate>()
                        .is_some_and(|gate| gate.is_on(spec.key(), principal))
                    {
                        view.features.push(spec.key().to_owned());
                    }
                }
            }
        }
        view
    }

    /// Returns one registered key's cached effective JSON and persistence metadata.
    ///
    /// # Panics
    /// With [`strict`](SettingsConfig::strict), when the key is not registered.
    #[must_use]
    pub fn entry(&self, key: &str) -> Option<CachedEntry> {
        let entry = self
            .snapshot()
            .entries
            .get(key)
            .map(crate::snapshot::SnapshotEntry::cached);
        if entry.is_none() {
            self.refuse_unregistered(key);
        }
        entry
    }

    fn refuse_unregistered(&self, key: &str) {
        if self.inner.config.strict {
            // The log of a panic does not say what it was about.
            tracing::error!(key, "the plugin reads a setting that it did not register");
            panic!("this plugin reads the setting {key}, which it did not register");
        }
    }

    /// Changes the snapshot in one step.
    pub(crate) fn change_snapshot<T>(&self, change: impl FnOnce(&mut Snapshot) -> T) -> T {
        let mut now = self
            .inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        change(Arc::make_mut(&mut now))
    }

    pub(crate) fn snapshot(&self) -> Arc<Snapshot> {
        self.inner
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}
