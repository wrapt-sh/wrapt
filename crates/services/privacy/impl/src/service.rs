//! The `Privacy` handle: what the composition root builds and every other part of the service
//! reaches the database, the clock, events, the graph, jobs, the registry and the object store
//! through.

use std::sync::{Arc, OnceLock, PoisonError, RwLock};

use wrapt_authz::{require_admin, require_step_up};
use wrapt_core::Ctx;
use wrapt_core::time::{Clock, Timestamp};
use wrapt_db::{Db, Tx};
use wrapt_events::Events;
use wrapt_graph::Graph;
use wrapt_jobs::{Jobs, WeakJobs};
use wrapt_privacy_api::{ActivitySource, PrivacyRegistry, SubjectResolver};

use crate::SCHEMA;
use crate::error::{AdminResult, PrivacyAdminError};
use crate::metrics::PrivacyMetrics;
use crate::store::PrivacyStore;

/// Who the active admins are, for the deadline alerts. The composition root implements it over
/// identity; the service never reads identity's tables.
#[async_trait::async_trait]
pub trait AdminDirectory: Send + Sync {
    /// The ids of every active admin.
    ///
    /// # Errors
    /// A message without personal data when the directory cannot be read; the deadline check
    /// fails and the job retries.
    async fn active_admins(&self, cx: &Ctx) -> Result<Vec<uuid::Uuid>, String>;
}

/// What the service needs from the platform.
#[derive(Clone)]
pub struct PrivacyDeps {
    /// The database.
    pub db: Db,
    /// Every time comes from this clock.
    pub clock: Arc<dyn Clock>,
    /// The event registry (with [`crate::module_events`] registered).
    pub events: Events,
    /// The graph, to resolve the entity of a legal hold.
    pub graph: Graph,
    /// The registry, when it is already built. The composition root builds it after every module
    /// registered, so it usually arrives later through [`Privacy::bind_registry`].
    pub registry: Option<Arc<PrivacyRegistry>>,
    /// The identifier resolvers; also bindable later through [`Privacy::bind_resolvers`].
    pub resolvers: Vec<Arc<dyn SubjectResolver>>,
    /// Where exports, the tombstone ledger and replay records go.
    pub store: Arc<dyn PrivacyStore>,
    /// The tombstone pepper (`PrivacyConfig::pepper_bytes`).
    pub pepper: Vec<u8>,
}

impl std::fmt::Debug for PrivacyDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PrivacyDeps").finish_non_exhaustive()
    }
}

pub(crate) struct Core {
    pub(crate) db: Db,
    // Where the modules' lookups run once the composition has bound it.
    pub(crate) lookup_db: OnceLock<Db>,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) events: Events,
    pub(crate) graph: Graph,
    pub(crate) store: Arc<dyn PrivacyStore>,
    pub(crate) pepper: Vec<u8>,
    // Built after every module registered its entry, so bound late.
    pub(crate) registry: RwLock<Option<Arc<PrivacyRegistry>>>,
    pub(crate) resolvers: OnceLock<Vec<Arc<dyn SubjectResolver>>>,
    // Bound after the jobs registry is built, because that registry holds this service's
    // handlers; held weakly so the two do not form a cycle.
    pub(crate) jobs: OnceLock<WeakJobs>,
    // The admins to alert; bound by the composition root, absent in a bare service.
    pub(crate) admins: OnceLock<Arc<dyn AdminDirectory>>,
    // The activities an administrator switches; bound by the composition root.
    pub(crate) activities: OnceLock<Arc<dyn ActivitySource>>,
    pub(crate) metrics: PrivacyMetrics,
}

/// The privacy service. Cheap to clone; clones share state.
#[derive(Clone)]
pub struct Privacy(pub(crate) Arc<Core>);

impl std::fmt::Debug for Privacy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Privacy")
            .field("registry", &self.registry().is_ok())
            .finish_non_exhaustive()
    }
}

impl Privacy {
    /// Builds the service.
    #[must_use]
    pub fn new(deps: PrivacyDeps) -> Self {
        let registry = RwLock::new(deps.registry);
        let resolvers = OnceLock::new();
        if !deps.resolvers.is_empty() {
            let _ = resolvers.set(deps.resolvers);
        }
        Self(Arc::new(Core {
            db: deps.db,
            lookup_db: OnceLock::new(),
            clock: deps.clock,
            events: deps.events,
            graph: deps.graph,
            store: deps.store,
            pepper: deps.pepper,
            registry,
            resolvers,
            jobs: OnceLock::new(),
            admins: OnceLock::new(),
            activities: OnceLock::new(),
            metrics: PrivacyMetrics::default(),
        }))
    }

    /// Binds the composition's jobs registry. Later calls leave the first binding in place.
    pub fn bind_jobs(&self, jobs: &Jobs) {
        let _ = self.0.jobs.set(jobs.downgrade());
    }

    /// Runs the lookups modules make (tombstones, holds, consents) on a small pool of their own
    /// (ADR-0003, PJ8i), because a module may ask while its transaction holds a connection of the
    /// main pool. Later calls leave the first binding in place.
    pub fn bind_lookup_db(&self, db: Db) {
        let _ = self.0.lookup_db.set(db);
    }

    /// Binds the registry once every module has registered. A later call replaces it: plugins
    /// come and go while the server runs.
    pub fn bind_registry(&self, registry: Arc<PrivacyRegistry>) {
        *self
            .0
            .registry
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(registry);
    }

    /// Binds the identifier resolvers. Later calls leave the first binding in place.
    pub fn bind_resolvers(&self, resolvers: Vec<Arc<dyn SubjectResolver>>) {
        let _ = self.0.resolvers.set(resolvers);
    }

    /// Binds the directory of active admins that the day-20 and day-25 alerts address. Without
    /// one the alerts carry no recipients. Later calls leave the first binding in place.
    pub fn bind_admins(&self, admins: Arc<dyn AdminDirectory>) {
        let _ = self.0.admins.set(admins);
    }

    /// Binds who knows the activities that the Record of Processing Activities lists with their
    /// switch. Later calls leave the first binding in place.
    pub fn bind_activities(&self, activities: Arc<dyn ActivitySource>) {
        let _ = self.0.activities.set(activities);
    }

    /// The active admins; empty before [`bind_admins`](Self::bind_admins).
    pub(crate) async fn active_admins(&self) -> AdminResult<Vec<uuid::Uuid>> {
        match self.0.admins.get() {
            None => Ok(Vec::new()),
            Some(directory) => {
                directory
                    .active_admins(&self.system_cx())
                    .await
                    .map_err(|message| {
                        tracing::warn!(%message, "privacy: the admin directory failed");
                        PrivacyAdminError::Unavailable
                    })
            }
        }
    }

    /// The platform's own context for the service's background work: the system actor.
    #[must_use]
    pub fn system_cx(&self) -> Ctx {
        Ctx::system("privacy", self.0.clock.clone())
    }

    /// The clock.
    #[must_use]
    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.0.clock
    }

    /// The database.
    #[must_use]
    pub fn db(&self) -> &Db {
        &self.0.db
    }

    /// The current instant.
    #[must_use]
    pub fn now(&self) -> Timestamp {
        self.0.clock.now()
    }

    /// The counters and gauges.
    #[must_use]
    pub fn metrics(&self) -> &PrivacyMetrics {
        &self.0.metrics
    }

    /// The registry.
    ///
    /// # Errors
    /// [`PrivacyAdminError::Unavailable`] before [`bind_registry`](Self::bind_registry).
    pub fn registry(&self) -> AdminResult<Arc<PrivacyRegistry>> {
        self.0
            .registry
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or(PrivacyAdminError::Unavailable)
    }

    pub(crate) fn resolvers(&self) -> &[Arc<dyn SubjectResolver>] {
        self.0.resolvers.get().map_or(&[], Vec::as_slice)
    }

    pub(crate) fn jobs(&self) -> AdminResult<Jobs> {
        self.0
            .jobs
            .get()
            .and_then(WeakJobs::upgrade)
            .ok_or(PrivacyAdminError::Unavailable)
    }

    /// A transaction as the privacy role acting as `cx`.
    pub(crate) async fn begin(&self, cx: &Ctx) -> AdminResult<Tx> {
        Ok(Tx::begin(&self.0.db, SCHEMA, cx).await?)
    }

    /// Admin only; agents are refused.
    pub(crate) fn admin(cx: &Ctx) -> AdminResult<()> {
        require_admin(cx.principal())?;
        Ok(())
    }

    /// Admin with a recent sign-in.
    pub(crate) fn admin_step_up(&self, cx: &Ctx) -> AdminResult<()> {
        require_admin(cx.principal())?;
        require_step_up(cx.principal(), cx.now())?;
        Ok(())
    }
}
