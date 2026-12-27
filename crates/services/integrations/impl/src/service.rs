//! The `Integrations` handle: what the composition root builds and every other part of the
//! service reaches the database, the clock, events, jobs, identity and the connectors through.

use std::sync::{Arc, OnceLock, Weak};

use url::Url;
use wrapt_core::Ctx;
use wrapt_core::time::Clock;
use wrapt_db::Db;
use wrapt_events::Events;
use wrapt_identity::Identity;
use wrapt_integrations_api::dto::{CatalogEntry, Descriptor};
use wrapt_integrations_api::sdk::{Connector, Host};
use wrapt_jobs::{Jobs, WeakJobs};
use wrapt_privacy_api::PrivacyService;

use crate::config::{IntegrationsConfig, KeyProviderKind};
use crate::credentials::Credentials;
use crate::crypto::{KeyProvider, LocalKeyProvider, Sealer};
use crate::error::{CoreError, CoreResult};
use crate::metrics::IngressMetrics;

/// What the service needs from the platform.
#[derive(Clone)]
pub struct IntegrationsDeps {
    /// The database.
    pub db: Db,
    /// Every time comes from this clock.
    pub clock: Arc<dyn Clock>,
    /// The event registry (with [`crate::module_events`] registered).
    pub events: Events,
    /// For the admins an org connection's re-authentication is addressed to.
    pub identity: Identity,
}

impl std::fmt::Debug for IntegrationsDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IntegrationsDeps").finish_non_exhaustive()
    }
}

/// Invalid construction settings. The text never contains a secret.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IntegrationsBuildError {
    /// The configuration is refused (the KMS provider, a malformed master key).
    #[error("invalid integrations configuration: {0}")]
    Config(String),
    /// Two connectors share an id.
    #[error("two connectors share the id `{0}`")]
    DuplicateConnector(String),
}

pub(crate) struct Core {
    pub(crate) db: Db,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) events: Events,
    pub(crate) identity: Identity,
    pub(crate) config: IntegrationsConfig,
    pub(crate) credentials: Credentials,
    pub(crate) connectors: Vec<Arc<dyn Connector>>,
    pub(crate) descriptors: Vec<Descriptor>,
    // Bound after the jobs registry is built, because the registry holds this service's
    // handlers; held weakly so the two do not form a cycle.
    pub(crate) jobs: OnceLock<WeakJobs>,
    // The OAuth redirect URL, bound by the composition root once the public origin is known.
    pub(crate) oauth_redirect: OnceLock<Url>,
    // The privacy service the consent records go to (bound by the composition root).
    pub(crate) privacy: OnceLock<Arc<dyn PrivacyService>>,
    // Which projects bind a provider resource (bound by the composition root once the projects
    // registry exists); unbound, nothing is routed and items are emitted unstamped.
    pub(crate) router: OnceLock<Arc<dyn wrapt_projects_api::ResourceRouter>>,
    // Streams a removable plugin owns (bound by the composition root); unbound, every stream runs.
    pub(crate) stream_owners: OnceLock<StreamOwners>,
    // Whether a provider's plugin is enabled right now (bound by the composition root); unbound,
    // every provider is available.
    pub(crate) provider_gate: OnceLock<ProviderGate>,
    pub(crate) metrics: Arc<IngressMetrics>,
}

/// The check that tells whether the plugin behind a provider is enabled (asked on every call).
pub(crate) type ProviderGate = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Which plugin module owns a stream, and whether that module is enabled right now.
pub(crate) struct StreamOwners {
    owners: std::collections::BTreeMap<String, String>,
    enabled: Arc<dyn Fn(&str) -> bool + Send + Sync>,
}

/// The integrations service. Cheap to clone; clones share state.
///
/// The connectors are handed in by the composition root, which also gives them
/// [`Integrations::host`] once this is built.
#[derive(Clone)]
pub struct Integrations(pub(crate) Arc<Core>);

impl std::fmt::Debug for Integrations {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Integrations")
            .field("providers", &self.0.descriptors.len())
            .field("key_configured", &self.0.credentials.is_configured())
            .finish_non_exhaustive()
    }
}

/// An [`Integrations`] held weakly, for connectors that live inside it.
#[derive(Clone)]
pub struct WeakIntegrations(pub(crate) Weak<Core>);

impl WeakIntegrations {
    /// The service, while some owner still holds it.
    #[must_use]
    pub fn upgrade(&self) -> Option<Integrations> {
        self.0.upgrade().map(Integrations)
    }
}

impl Integrations {
    /// Builds the service. The key provider comes from the configuration: `local` with a valid
    /// `local_master_key`, or none (the service then runs unconfigured: the catalog and lists
    /// work, connecting answers `integrations_key_missing`).
    ///
    /// # Errors
    /// [`IntegrationsBuildError::Config`] for `key_provider = "kms"` or a malformed master key;
    /// [`IntegrationsBuildError::DuplicateConnector`].
    pub fn new(
        deps: IntegrationsDeps,
        config: IntegrationsConfig,
        connectors: Vec<Arc<dyn Connector>>,
    ) -> Result<Self, IntegrationsBuildError> {
        if config.key_provider == KeyProviderKind::Kms {
            return Err(IntegrationsBuildError::Config(
                "the KMS key provider is not built yet (production track)".to_owned(),
            ));
        }
        let provider: Option<Arc<dyn KeyProvider>> = match &config.local_master_key {
            None => None,
            Some(_) => {
                let key = config.master_key().ok_or_else(|| {
                    IntegrationsBuildError::Config(
                        "local_master_key must be the base64 of exactly 32 bytes".to_owned(),
                    )
                })?;
                Some(Arc::new(LocalKeyProvider::new(key)))
            }
        };
        Self::with_key_provider(deps, config, connectors, provider)
    }

    /// As [`new`](Self::new) with an explicit key provider (tests, and the KMS provider later).
    ///
    /// # Errors
    /// [`IntegrationsBuildError::DuplicateConnector`].
    pub fn with_key_provider(
        deps: IntegrationsDeps,
        config: IntegrationsConfig,
        connectors: Vec<Arc<dyn Connector>>,
        provider: Option<Arc<dyn KeyProvider>>,
    ) -> Result<Self, IntegrationsBuildError> {
        let descriptors: Vec<Descriptor> = connectors.iter().map(|c| c.descriptor()).collect();
        for (i, d) in descriptors.iter().enumerate() {
            if descriptors[..i].iter().any(|other| other.id == d.id) {
                return Err(IntegrationsBuildError::DuplicateConnector(d.id.clone()));
            }
        }
        let sealer = provider.map(|p| Sealer::new(p, deps.clock.clone()));
        Ok(Self(Arc::new(Core {
            credentials: Credentials::new(sealer, deps.clock.clone()),
            db: deps.db,
            clock: deps.clock,
            events: deps.events,
            identity: deps.identity,
            config,
            connectors,
            descriptors,
            jobs: OnceLock::new(),
            oauth_redirect: OnceLock::new(),
            privacy: OnceLock::new(),
            router: OnceLock::new(),
            stream_owners: OnceLock::new(),
            provider_gate: OnceLock::new(),
            metrics: Arc::new(IngressMetrics::default()),
        })))
    }

    /// Binds the projects registry's reverse lookup of resource bindings (ADR-0112): items whose
    /// connector names a resource are emitted once per project that binds it, stamped with the
    /// project. Later calls leave the first binding in place.
    pub fn bind_resource_router(&self, router: Arc<dyn wrapt_projects_api::ResourceRouter>) {
        let _ = self.0.router.set(router);
    }

    /// The projects each item is emitted in: its binding's projects, in id order. Empty for an item
    /// with no binding, when no router is bound, and while isolation is off (the router answers
    /// nothing): the item is then emitted once, unstamped, exactly as before.
    ///
    /// # Errors
    /// [`CoreError::Router`] when the registry cannot answer (the caller retries).
    pub(crate) async fn item_projects(
        &self,
        items: &[wrapt_integrations_api::sdk::NormalizedItem],
    ) -> crate::error::CoreResult<Vec<Vec<uuid::Uuid>>> {
        let Some(router) = self.0.router.get() else {
            return Ok(vec![Vec::new(); items.len()]);
        };
        let mut cache: std::collections::HashMap<(&str, &str), Vec<uuid::Uuid>> =
            std::collections::HashMap::new();
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            let Some((kind, external_id)) = &item.binding else {
                out.push(Vec::new());
                continue;
            };
            let key = (kind.as_str(), external_id.as_str());
            if let Some(known) = cache.get(&key) {
                out.push(known.clone());
                continue;
            }
            let projects: Vec<uuid::Uuid> = router
                .projects_for(kind, external_id)
                .await
                .map_err(|e| crate::error::CoreError::Router(e.to_string()))?
                .into_iter()
                .map(|p| p.as_uuid())
                .collect();
            cache.insert(key, projects.clone());
            out.push(projects);
        }
        Ok(out)
    }

    /// Binds the owners of provider streams (`stream -> module`) and the check that tells whether
    /// a module is enabled. A stream whose owner is not enabled is not polled and its sync waits:
    /// its cursor is kept and it is not marked failed. Streams with no owner always run. Later
    /// calls leave the first binding in place.
    pub fn bind_stream_owners(
        &self,
        owners: std::collections::BTreeMap<String, String>,
        enabled: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    ) {
        let _ = self.0.stream_owners.set(StreamOwners { owners, enabled });
    }

    /// Binds the provider-availability gate (PL6-2): `available(provider)` says whether the plugin
    /// that owns the provider is enabled right now, and is asked on every call. While it says no,
    /// [`provider_configured`](Self::provider_configured) is false, connecting, reconnecting,
    /// starting or finishing OAuth are refused with `ProviderNotConfigured` and
    /// [`ensure_configured`](Self::ensure_configured) skips the provider. Listing, reading,
    /// revoking and deleting connections, stored credentials and the privacy paths are exempt.
    /// Unbound, every provider is available. Later calls leave the first binding in place.
    pub fn bind_provider_gate(&self, available: Arc<dyn Fn(&str) -> bool + Send + Sync>) {
        let _ = self.0.provider_gate.set(available);
    }

    /// Whether the plugin behind `provider` is enabled right now.
    pub(crate) fn provider_available(&self, provider: &str) -> bool {
        self.0.provider_gate.get().is_none_or(|gate| gate(provider))
    }

    /// Whether `stream` may run now (its owning plugin, if any, is enabled).
    pub(crate) fn stream_runs(&self, stream: &str) -> bool {
        self.0.stream_owners.get().is_none_or(|o| {
            o.owners
                .get(stream)
                .is_none_or(|module| (o.enabled)(module))
        })
    }

    /// Binds the composition's jobs registry. Later calls leave the first binding in place.
    pub fn bind_jobs(&self, jobs: &Jobs) {
        let _ = self.0.jobs.set(jobs.downgrade());
    }

    /// Binds the OAuth redirect URL (`<public origin>/api/v1/integrations/oauth/callback`, the
    /// one URL the owner registers with each provider). Later calls leave the first in place.
    /// Without it OAuth flows answer `provider_not_configured`.
    pub fn bind_oauth_redirect(&self, url: Url) {
        let _ = self.0.oauth_redirect.set(url);
    }

    /// Binds the privacy service the `mail_send` consent record is written through (ADR-0019 §4,
    /// ADR-0110). Without it a granted email feature is audited but writes no consent row.
    /// Later calls leave the first binding in place.
    pub fn bind_privacy(&self, privacy: Arc<dyn PrivacyService>) {
        let _ = self.0.privacy.set(privacy);
    }

    /// A weak handle for connectors and other holders that must not keep the service alive.
    #[must_use]
    pub fn downgrade(&self) -> WeakIntegrations {
        WeakIntegrations(Arc::downgrade(&self.0))
    }

    /// The [`Host`] the composition root hands to the connectors that implement the domain
    /// traits (`GithubRepoAccess`, `GithubApi`). It holds the service weakly: after the
    /// service is dropped its calls answer `Unavailable`.
    #[must_use]
    pub fn host(&self) -> Arc<dyn Host> {
        Arc::new(self.downgrade())
    }

    /// The settings this service was built with.
    #[must_use]
    pub fn config(&self) -> &IntegrationsConfig {
        &self.0.config
    }

    /// The credential store (crate-internal reads, write-only for everyone else).
    #[must_use]
    pub fn credentials(&self) -> &Credentials {
        &self.0.credentials
    }

    /// The webhook ingress counters.
    #[must_use]
    pub fn ingress_metrics(&self) -> &IngressMetrics {
        &self.0.metrics
    }

    /// The database.
    #[must_use]
    pub fn db(&self) -> &Db {
        &self.0.db
    }

    /// The clock.
    #[must_use]
    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.0.clock
    }

    /// The event registry.
    #[must_use]
    pub fn events(&self) -> &Events {
        &self.0.events
    }

    /// Whether an encryption key is configured (otherwise connecting answers
    /// `integrations_key_missing`).
    #[must_use]
    pub fn key_configured(&self) -> bool {
        self.0.credentials.is_configured()
    }

    /// The connector for a provider id.
    #[must_use]
    pub fn connector(&self, provider: &str) -> Option<&Arc<dyn Connector>> {
        let index = self.0.descriptors.iter().position(|d| d.id == provider)?;
        self.0.connectors.get(index)
    }

    /// The descriptor for a provider id.
    #[must_use]
    pub fn descriptor(&self, provider: &str) -> Option<&Descriptor> {
        self.0.descriptors.iter().find(|d| d.id == provider)
    }

    /// The catalog: every descriptor with whether this server can use the provider now.
    #[must_use]
    pub fn catalog_entries(&self) -> Vec<CatalogEntry> {
        self.0
            .descriptors
            .iter()
            .map(|d| CatalogEntry {
                descriptor: d.clone(),
                configured: self.provider_configured(&d.id),
            })
            .collect()
    }

    /// Whether the server holds what the provider needs: an encryption key, and for GitHub and
    /// Google and Zoom their settings (`github_user` also needs the App's client id and secret) (the composition clears an unusable section). Granola need
    /// nothing more: their secret is the connection's own (Granola's workspace key), and the
    /// composition registers Granola only with a usable base URL.
    #[must_use]
    pub fn provider_configured(&self, provider: &str) -> bool {
        self.key_configured()
            && self.provider_available(provider)
            && match provider {
                "github" => self.0.config.github.is_some(),
                "github_user" => self
                    .0
                    .config
                    .github
                    .as_ref()
                    .is_some_and(crate::config::GithubAppConfig::user_oauth_configured),
                "google" => self.0.config.google.is_some(),
                "digitalocean" => self.0.config.digitalocean.is_some(),
                "zoom" => self.0.config.zoom.as_ref().is_some_and(|z| z.is_complete()),
                _ => true,
            }
    }

    /// The platform's own context for the service's background work: the system actor.
    #[must_use]
    pub fn system_cx(&self) -> Ctx {
        Ctx::system("integrations", self.0.clock.clone())
    }

    /// The jobs registry.
    ///
    /// # Errors
    /// [`CoreError::JobsUnavailable`] before [`bind_jobs`](Self::bind_jobs) or after the registry
    /// is dropped.
    pub fn jobs(&self) -> CoreResult<Jobs> {
        self.0
            .jobs
            .get()
            .and_then(WeakJobs::upgrade)
            .ok_or(CoreError::JobsUnavailable)
    }
}
