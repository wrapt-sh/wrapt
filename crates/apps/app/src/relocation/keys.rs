//! The key registry of a move (OV4f plan D5): every key the self-hosting docs name, with the way
//! to read it from the configuration, the way to set it (the target's overlay, Group D), the
//! stores it protects and the probe of each store. A move carries the database but never the keys
//! themselves in a check: the manifest holds a **check value**, a keyed hash of a fixed label, so
//! equal values prove equal keys without revealing them.
//!
//! The **source self-check** reads one row of every store that has rows and decrypts it with the
//! key this instance was built with. A store with rows whose key is not configured, or whose row
//! does not open, blocks the move: "this computer cannot read its own ...".

use std::collections::BTreeMap;
use std::sync::Arc;

use wrapt_config::Secret;
use wrapt_core::{Ctx, KeyProbe};
use wrapt_relocation::crypto::check_value;
use wrapt_relocation_api::{KeyEntry, StoreEntry};

use crate::Platform;
use crate::config::AppConfig;

/// A store a key protects: the stores with a probe. A hash-only store (the privacy tombstones,
/// the analytics email hashes) and a key with no store need only the check value.
#[derive(Debug, Clone, Copy)]
pub struct StoreDef {
    /// The store, `<schema>.<table>`, or `privacy.replay` for the replay objects.
    pub name: &'static str,
}

/// One key of the registry.
pub struct KeyDef {
    /// The registry name (the manifest's).
    pub name: &'static str,
    /// The setting that holds it, for messages and the docs.
    pub setting: &'static str,
    /// Reads the configured value; `None` when it is not set.
    pub get: fn(&AppConfig) -> Option<String>,
    /// Sets the value in a configuration (the target's overlay, plan D9).
    pub set: fn(&mut AppConfig, String),
    /// The stores it protects.
    pub stores: &'static [StoreDef],
}

impl std::fmt::Debug for KeyDef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyDef")
            .field("name", &self.name)
            .field("setting", &self.setting)
            .finish_non_exhaustive()
    }
}

fn text(value: &Option<Secret>) -> Option<String> {
    value
        .as_ref()
        .map(|s| s.expose().trim().to_owned())
        .filter(|s| !s.is_empty())
}

const NONE: &[StoreDef] = &[];

/// Every key, in a stable order.
pub const REGISTRY: &[KeyDef] = &[
    KeyDef {
        name: "privacy_pepper",
        setting: "WRAPT__PRIVACY__PEPPER",
        get: |c| text(&c.privacy.pepper),
        set: |c, v| c.privacy.pepper = Some(Secret::new(v)),
        stores: &[StoreDef {
            name: "privacy.replay",
        }],
    },
    KeyDef {
        name: "provider_secret_key",
        setting: "WRAPT__IDENTITY__PROVIDER_SECRET_KEY",
        get: |c| text(&c.identity.provider_secret_key),
        set: |c, v| c.identity.provider_secret_key = Some(Secret::new(v)),
        stores: &[StoreDef {
            name: "identity.auth_provider_secret",
        }],
    },
    #[cfg(feature = "bundled-plugins")]
    KeyDef {
        name: "revenue_archive_key",
        setting: "WRAPT__REVENUE__ARCHIVE__MASTER_KEY",
        get: |c| text(&c.revenue.archive.master_key),
        set: |c, v| c.revenue.archive.master_key = Some(Secret::new(v)),
        stores: &[StoreDef {
            name: "revenue.pii_key",
        }],
    },
    KeyDef {
        name: "integrations_master_key",
        setting: "WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY",
        get: |c| text(&c.integrations.local_master_key),
        set: |c, v| c.integrations.local_master_key = Some(Secret::new(v)),
        stores: &[
            StoreDef {
                name: "integrations.credential",
            },
            StoreDef {
                name: "integrations.issued_token",
            },
            StoreDef {
                name: "plugins.service_credential",
            },
        ],
    },
    KeyDef {
        name: "threads_seat_key",
        setting: "WRAPT__THREADS__SEAT_KEY",
        get: |c| text(&c.threads.seat_key),
        set: |c, v| c.threads.seat_key = Some(Secret::new(v)),
        stores: &[StoreDef {
            name: "threads.pool_credential",
        }],
    },
    KeyDef {
        name: "media_grant_key",
        setting: "WRAPT__FILES__MEDIA__GRANT_KEY",
        get: |c| c.files.as_ref().and_then(|f| text(&f.media.grant_key)),
        set: |c, v| {
            if let Some(files) = c.files.as_mut() {
                files.media.grant_key = Some(Secret::new(v));
            }
        },
        stores: NONE,
    },
    KeyDef {
        name: "ticket_signing_key",
        setting: "WRAPT__IDENTITY__TICKETS__SIGNING_KEY",
        get: |c| text(&c.identity.tickets.signing_key),
        set: |c, v| c.identity.tickets.signing_key = Some(Secret::new(v)),
        stores: NONE,
    },
    KeyDef {
        name: "console_ssh_ca_key",
        setting: "WRAPT__CONSOLE__SSH__CA_KEY",
        get: |c| text(&c.console.ssh.ca_key),
        set: |c, v| c.console.ssh.ca_key = Some(Secret::new(v)),
        stores: NONE,
    },
    #[cfg(feature = "bundled-plugins")]
    KeyDef {
        name: "analytics_email_pepper",
        setting: "WRAPT__ANALYTICS__EMAIL_PEPPER",
        get: |c| text(&c.analytics.email_pepper),
        set: |c, v| c.analytics.email_pepper = Some(Secret::new(v)),
        stores: NONE,
    },
];

/// The key `name` of the registry.
#[must_use]
pub fn key(name: &str) -> Option<&'static KeyDef> {
    REGISTRY.iter().find(|k| k.name == name)
}

/// The configured value of every key this process was built with, kept in memory only. Never
/// printed: `Debug` shows names.
#[derive(Clone, Default)]
pub struct KeyValues(Arc<BTreeMap<&'static str, Secret>>);

impl std::fmt::Debug for KeyValues {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.0.keys()).finish()
    }
}

impl KeyValues {
    /// Reads every key of the registry from `config`.
    #[must_use]
    pub fn from_config(config: &AppConfig) -> Self {
        Self(Arc::new(
            REGISTRY
                .iter()
                .filter_map(|k| (k.get)(config).map(|v| (k.name, Secret::new(v))))
                .collect(),
        ))
    }

    /// Whether the key is configured.
    #[must_use]
    pub fn configured(&self, name: &str) -> bool {
        self.0.contains_key(name)
    }

    /// The configured value (callers hand it to the overlay and to nothing else).
    #[must_use]
    pub fn value(&self, name: &str) -> Option<&str> {
        self.0.get(name).map(Secret::expose)
    }

    /// The check value of the key, when it is configured.
    #[must_use]
    pub fn check(&self, name: &str) -> Option<String> {
        self.value(name).map(|v| check_value(v.as_bytes(), name))
    }
}

/// What the probe of one store found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreReport {
    /// The store.
    pub name: &'static str,
    /// The key that protects it.
    pub key: &'static str,
    /// The store holds at least one row (or object).
    pub has_rows: bool,
    /// What reading and decrypting one row found.
    pub probe: KeyProbe,
}

/// One key of the report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyReport {
    /// The registry name.
    pub name: &'static str,
    /// The setting that holds it.
    pub setting: &'static str,
    /// Whether this instance has it configured.
    pub configured: bool,
    /// The check value, when configured.
    pub check: Option<String>,
    /// The stores it protects and what their probes found.
    pub stores: Vec<StoreReport>,
}

/// The whole self-check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeysReport {
    /// Every key of the registry.
    pub keys: Vec<KeyReport>,
}

impl KeysReport {
    /// The stores whose probe failed: each blocks the move.
    #[must_use]
    pub fn failures(&self) -> Vec<&StoreReport> {
        self.keys
            .iter()
            .flat_map(|k| &k.stores)
            .filter(|s| matches!(s.probe, KeyProbe::Failed(_)))
            .collect()
    }

    /// Whether the move may go on as far as the keys are concerned.
    #[must_use]
    pub fn passes(&self) -> bool {
        self.failures().is_empty()
    }

    /// The manifest's `keys`.
    #[must_use]
    pub fn manifest_keys(&self) -> Vec<KeyEntry> {
        self.keys
            .iter()
            .map(|k| KeyEntry {
                name: k.name.to_owned(),
                configured: k.configured,
                check: k.check.clone().unwrap_or_default(),
            })
            .collect()
    }

    /// The manifest's `stores`.
    #[must_use]
    pub fn manifest_stores(&self) -> Vec<StoreEntry> {
        self.keys
            .iter()
            .flat_map(|k| &k.stores)
            .map(|s| StoreEntry {
                name: s.name.to_owned(),
                key: s.key.to_owned(),
                has_rows: s.has_rows,
            })
            .collect()
    }
}

/// Why a probe could not run at all (a database or object-store failure, not a key problem).
#[derive(Debug, thiserror::Error)]
#[error("the key probe of {store} could not run: {reason}")]
pub struct ProbeError {
    /// The store.
    pub store: &'static str,
    /// Why (no value).
    pub reason: String,
}

fn failed(store: &'static str, error: impl std::fmt::Display) -> ProbeError {
    tracing::warn!(%error, store, "a key probe could not run");
    ProbeError {
        store,
        reason: "the store could not be read".to_owned(),
    }
}

impl Platform {
    /// Runs the probe of `store` with the key this process was built with.
    async fn probe_store(&self, store: &'static str) -> Result<KeyProbe, ProbeError> {
        let cx = Ctx::system("relocation.keys", Arc::clone(&self.clock));
        match store {
            "privacy.replay" => self
                .privacy
                .probe_replay()
                .await
                .map_err(|e| failed(store, e)),
            "identity.auth_provider_secret" => self
                .identity
                .probe_provider_secret()
                .await
                .map_err(|e| failed(store, e)),
            #[cfg(feature = "bundled-plugins")]
            "revenue.pii_key" => {
                let keys: Arc<dyn wrapt_revenue::KeyWrapper> = self
                    .revenue
                    .archive
                    .master_key
                    .as_ref()
                    .and_then(|k| wrapt_revenue::LocalKeyWrapper::from_base64(k.expose()))
                    .map_or_else(
                        || {
                            Arc::new(wrapt_revenue::NoKeyWrapper)
                                as Arc<dyn wrapt_revenue::KeyWrapper>
                        },
                        |w| Arc::new(w),
                    );
                wrapt_revenue::probe_pii_key(&self.db, &cx, keys.as_ref())
                    .await
                    .map_err(|e| failed(store, e))
            }
            "integrations.credential" => self
                .integrations
                .probe_credentials(&cx)
                .await
                .map_err(|e| failed(store, e)),
            "integrations.issued_token" => self
                .integrations
                .probe_issued_tokens(&cx)
                .await
                .map_err(|e| failed(store, e)),
            "plugins.service_credential" => self
                .plugins
                .probe_signing_secret(&cx)
                .await
                .map_err(|e| failed(store, e)),
            "threads.pool_credential" => {
                let deps = crate::modules::threads::deps(self);
                wrapt_threads::seats::probe_pool_credential(&self.db, &cx, deps.seats.as_ref())
                    .await
                    .map_err(|e| failed(store, e))
            }
            _ => Ok(KeyProbe::Empty),
        }
    }
}

impl Platform {
    /// The key self-check (plan D5): every key's check value and one probed row of every store.
    ///
    /// # Errors
    /// A probe could not run (the database or the object store failed).
    pub async fn key_report(&self) -> Result<KeysReport, ProbeError> {
        let mut keys = Vec::with_capacity(REGISTRY.len());
        for def in REGISTRY {
            let mut stores = Vec::with_capacity(def.stores.len());
            for store in def.stores {
                let probe = self.probe_store(store.name).await?;
                stores.push(StoreReport {
                    name: store.name,
                    key: def.name,
                    has_rows: probe != KeyProbe::Empty,
                    probe,
                });
            }
            keys.push(KeyReport {
                name: def.name,
                setting: def.setting,
                configured: self.keys.configured(def.name),
                check: self.keys.check(def.name),
                stores,
            });
        }
        Ok(KeysReport { keys })
    }
}
