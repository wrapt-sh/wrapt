//! The Directory adapter (ADR-0126): registers the schema, its migrations and its privacy entry,
//! and turns the delegations the manifests allow into the write and read handles the dependent
//! plugins' adapters use, and registers the drift checker. Routes follow in later steps.

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use wrapt_directory::{DirectoryReader, DirectoryWriter};
use wrapt_directory_api::{DirectoryError, DirectoryReads, DirectoryWrites};

use crate::plugin_gate::PluginGate;
use crate::services::plugin_delegations::PluginDelegations;
use crate::services::plugins::first_party_directory;
use crate::{AppBuilder, Platform};

pub(crate) mod creation;
pub mod openers;
pub mod resolve;
pub mod seam;
pub(crate) mod sources;

/// The Directory's handles, empty until the platform exists. A dependent plugin's adapter keeps
/// a clone from the registration `Lates` and asks for its writer when it builds its own handles
/// (the platform exists by then).
#[derive(Clone, Default)]
pub(crate) struct DirectoryHandles {
    built: Arc<OnceLock<Built>>,
}

struct Built {
    reads: Arc<dyn DirectoryReads>,
    writers: BTreeMap<String, DirectoryWriter>,
}

/// One writer per plugin that holds a delegation of the Directory. The writer carries the
/// delegation, so its plugin id is the `source_plugin` of everything it writes, and the
/// platform's graph (it registers `P`/`C` entities, DR5b), events (it emits `directory.*`
/// inside the delegated scope) and the resolver configuration (`ensure_person` applies the CRM's
/// matching rules without the CRM), and what its plugin's manifest adds.
fn writers_of(
    delegations: &PluginDelegations,
    graph: &wrapt_graph::Graph,
    events: &wrapt_events::Events,
    resolver: &wrapt_directory::ResolverConfig,
) -> BTreeMap<String, DirectoryWriter> {
    delegations
        .pairs()
        .filter(|(_, foundation)| *foundation == wrapt_directory_api::MODULE)
        .filter_map(|(dependent, foundation)| {
            let delegation = delegations.get(dependent, foundation)?;
            let writer = DirectoryWriter::new(delegation.clone())
                .with_graph(graph.clone())
                .with_events(events.clone())
                .with_resolver(resolver.clone())
                .with_declared(
                    first_party_directory()
                        .get(dependent)
                        .cloned()
                        .unwrap_or_default(),
                );
            Some((dependent.to_owned(), writer))
        })
        .collect()
}

/// [`writers_of`] the platform, each with the state of the plugins, which decides whether its
/// plugin's creation sources make anything.
fn writers(p: &Platform) -> BTreeMap<String, DirectoryWriter> {
    let plugins: Arc<dyn wrapt_directory::ExtensionCatalog> = Arc::new(InstalledExtensions {
        plugins: p.plugins.clone(),
    });
    writers_of(
        &p.delegations,
        &p.graph,
        &p.events,
        &resolve::resolver_config(p),
    )
    .into_iter()
    .map(|(plugin, writer)| (plugin, writer.with_plugins(Arc::clone(&plugins))))
    .collect()
}

/// The write handle of `plugin` for adapters that build their handles from the platform alone
/// (the CRM's `deps` is called from many modules): the same writer `DirectoryHandles` hands
/// out, from the platform's delegations. A plugin that holds no delegation gets a handle that
/// refuses every write with `Unavailable`, and the composition fails when an adapter asked for
/// one, so a mistake in the manifests never reaches a running server.
pub(crate) fn writes_of(platform: &Platform, plugin: &str) -> Arc<dyn DirectoryWrites> {
    writers(platform).remove(plugin).map_or_else(
        || -> Arc<dyn DirectoryWrites> {
            platform
                .delegations
                .refuse(plugin, wrapt_directory_api::MODULE);
            Arc::new(NoDelegation)
        },
        |writer| Arc::new(writer),
    )
}

/// The write handle of `plugin` for tests and tools: the same writer the plugin's adapter uses
/// (`writes_of`), so a test can create people as that plugin would.
#[must_use]
pub fn writer_for(platform: &Platform, plugin: &str) -> Arc<dyn DirectoryWrites> {
    writes_of(platform, plugin)
}

/// Administrators' merges in the Directory (DR5b task 2), over the platform's handles. DR5c
/// exposes them through REST and MCP.
#[must_use]
pub fn merges(platform: &Platform) -> Arc<dyn wrapt_directory_api::DirectoryMerges> {
    Arc::new(wrapt_directory::DirectoryMerger::new(
        platform.db.clone(),
        platform.graph.clone(),
        platform.events.clone(),
        resolve::resolver_config(platform).access_module,
        Some(Arc::new(platform.projects.clone())),
    ))
}

/// The plugins' names and states for the peek, over the plugins service (read as the platform:
/// a member's peek shows which plugins hold a record, never what an admin screen would).
struct PluginNames {
    plugins: wrapt_plugins::Plugins,
    clock: Arc<dyn wrapt_core::time::Clock>,
}

#[async_trait::async_trait]
impl wrapt_directory_api::PluginLabels for PluginNames {
    async fn labels(&self, ids: &[String]) -> Vec<wrapt_directory_api::PluginLabel> {
        use wrapt_plugins_api::PluginsService;
        let cx = wrapt_core::Ctx::system("directory.peek", self.clock.clone());
        match self.plugins.list(&cx).await {
            Ok(all) => all
                .into_iter()
                .filter(|p| ids.contains(&p.id))
                .map(|p| wrapt_directory_api::PluginLabel {
                    id: p.id,
                    name: p.name,
                    state: p.state.as_str().to_owned(),
                })
                .collect(),
            Err(error) => {
                tracing::warn!(%error, "directory: plugin names unavailable for the peek");
                Vec::new()
            }
        }
    }
}

/// What the installed plugins add to the Directory: the embedded manifests of the first-party
/// plugins and the stored ones of the others, with each plugin's state.
struct InstalledExtensions {
    plugins: wrapt_plugins::Plugins,
}

#[async_trait::async_trait]
impl wrapt_directory::ExtensionCatalog for InstalledExtensions {
    async fn hold(&self, tx: &mut wrapt_db::Tx) -> Result<(), DirectoryError> {
        self.plugins.hold(tx).await.map_err(|error| {
            tracing::warn!(%error, "directory: the installed plugins could not be held");
            DirectoryError::Unavailable
        })
    }

    async fn try_hold(&self, tx: &mut wrapt_db::Tx) -> Result<bool, DirectoryError> {
        self.plugins.try_hold(tx).await.map_err(|error| {
            tracing::warn!(%error, "directory: the installed plugins could not be held");
            DirectoryError::Unavailable
        })
    }

    async fn installed(
        &self,
        cx: &wrapt_core::Ctx,
    ) -> Result<Vec<wrapt_directory::PluginExtensions>, DirectoryError> {
        let installed = self.plugins.installed(cx).await.map_err(|error| {
            tracing::warn!(%error, "directory: the installed plugins could not be read");
            DirectoryError::Unavailable
        })?;
        Ok(installed
            .into_iter()
            .filter_map(|p| {
                let provides = match p.manifest {
                    Some(manifest) => manifest.provides.directory,
                    None => first_party_directory().get(&p.id)?.clone(),
                };
                (!provides.is_empty()).then(|| wrapt_directory::PluginExtensions {
                    enabled: p.state == wrapt_plugins_api::PluginState::Enabled,
                    plugin: p.id,
                    provides,
                })
            })
            .collect())
    }
}

/// The handle of a plugin with no delegation of the Directory.
struct NoDelegation;

#[async_trait::async_trait]
impl DirectoryWrites for NoDelegation {
    async fn register_entity(
        &self,
        _: &mut (dyn std::any::Any + Send),
        _: &wrapt_directory_api::RegisterEntity,
    ) -> Result<wrapt_directory_api::RegisteredEntity, DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn ensure_person(
        &self,
        _: &mut (dyn std::any::Any + Send),
        _: &wrapt_directory_api::EnsurePerson,
    ) -> Result<wrapt_directory_api::Ensured, DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn ensure_organization(
        &self,
        _: &mut (dyn std::any::Any + Send),
        _: &wrapt_directory_api::EnsureOrganization,
    ) -> Result<wrapt_directory_api::EnsuredOrganization, DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn source_on_since(
        &self,
        _: &mut (dyn std::any::Any + Send),
        _: &str,
    ) -> Result<Option<wrapt_core::Timestamp>, DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn source_made(
        &self,
        _: &mut (dyn std::any::Any + Send),
        _: &[uuid::Uuid],
    ) -> Result<std::collections::BTreeMap<uuid::Uuid, String>, DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn claim_source_made(
        &self,
        _: &mut (dyn std::any::Any + Send),
        _: &wrapt_directory_api::ClaimRecord,
    ) -> Result<Option<wrapt_directory_api::ClaimedRecord>, DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn take_over(
        &self,
        _: &mut (dyn std::any::Any + Send),
        _: uuid::Uuid,
    ) -> Result<(), DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn present_entities(
        &self,
        _: &mut (dyn std::any::Any + Send),
        _: &[uuid::Uuid],
    ) -> Result<Vec<uuid::Uuid>, DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn trash_person(
        &self,
        _: &mut (dyn std::any::Any + Send),
        _: &wrapt_directory_api::PersonUpsert,
    ) -> Result<wrapt_directory_api::TrashOutcome, DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn trash_organization(
        &self,
        _: &mut (dyn std::any::Any + Send),
        _: &wrapt_directory_api::OrganizationUpsert,
    ) -> Result<wrapt_directory_api::TrashOutcome, DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn upsert_person(
        &self,
        _: &mut (dyn std::any::Any + Send),
        _: &wrapt_directory_api::PersonUpsert,
    ) -> Result<(), DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn upsert_organization(
        &self,
        _: &mut (dyn std::any::Any + Send),
        _: &wrapt_directory_api::OrganizationUpsert,
    ) -> Result<(), DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn upsert_account(
        &self,
        _: &mut (dyn std::any::Any + Send),
        _: &wrapt_directory_api::AccountUpsert,
    ) -> Result<uuid::Uuid, DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn assert_identifier(
        &self,
        _: &mut (dyn std::any::Any + Send),
        _: &wrapt_directory_api::AssertIdentifier,
    ) -> Result<wrapt_directory_api::AssertOutcome, DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn retract_identifier(
        &self,
        _: &mut (dyn std::any::Any + Send),
        _: &wrapt_directory_api::RetractIdentifier,
    ) -> Result<(), DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn assert_relation(
        &self,
        _: &mut (dyn std::any::Any + Send),
        _: &wrapt_directory_api::AssertRelation,
    ) -> Result<(), DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn record_closed_relation(
        &self,
        _: &mut (dyn std::any::Any + Send),
        _: &wrapt_directory_api::AssertRelation,
        _: wrapt_core::Timestamp,
    ) -> Result<(), DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn retract_relation(
        &self,
        _: &mut (dyn std::any::Any + Send),
        _: &wrapt_directory_api::RetractRelation,
    ) -> Result<(), DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn sync_identifiers(
        &self,
        _: &mut (dyn std::any::Any + Send),
        _: uuid::Uuid,
        _: wrapt_directory_api::IdentifierKind,
        _: &[wrapt_directory_api::AssertIdentifier],
    ) -> Result<(), DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn sync_relations(
        &self,
        _: &mut (dyn std::any::Any + Send),
        _: uuid::Uuid,
        _: wrapt_directory_api::RelationKind,
        _: &[wrapt_directory_api::AssertRelation],
    ) -> Result<(), DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn merge(
        &self,
        _: &mut (dyn std::any::Any + Send),
        _: &wrapt_directory_api::MergeEntities,
    ) -> Result<wrapt_directory_api::MergeDone, DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn mirror_merge(
        &self,
        _: &mut (dyn std::any::Any + Send),
        _: &wrapt_directory_api::MergeMirror,
    ) -> Result<(), DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn mark_erased(
        &self,
        _: &mut (dyn std::any::Any + Send),
        _: uuid::Uuid,
    ) -> Result<(), DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn purge_entity(
        &self,
        _: &mut (dyn std::any::Any + Send),
        _: uuid::Uuid,
    ) -> Result<(), DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn purge_source(&self, _: &mut (dyn std::any::Any + Send)) -> Result<(), DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn mark_backfill_complete(
        &self,
        _: &mut (dyn std::any::Any + Send),
    ) -> Result<(), DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn backfill_needed(
        &self,
        _: &mut (dyn std::any::Any + Send),
    ) -> Result<bool, DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn source_statements_after(
        &self,
        _: &mut (dyn std::any::Any + Send),
        _: Option<uuid::Uuid>,
        _: i64,
    ) -> Result<Vec<wrapt_directory_api::SourceStatement>, DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn end_source_statements(
        &self,
        _: &mut (dyn std::any::Any + Send),
        _: &[uuid::Uuid],
    ) -> Result<u64, DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn source_entities_after(
        &self,
        _: &mut (dyn std::any::Any + Send),
        _: wrapt_directory_api::SourceKind,
        _: Option<uuid::Uuid>,
        _: i64,
    ) -> Result<Vec<wrapt_directory_api::SourceEntity>, DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn upsert_domain_rule(
        &self,
        _: &mut (dyn std::any::Any + Send),
        _: &wrapt_directory_api::DomainRule,
    ) -> Result<(), DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn delete_domain_rule(
        &self,
        _: &mut (dyn std::any::Any + Send),
        _: &str,
    ) -> Result<(), DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn upsert_match_override(
        &self,
        _: &mut (dyn std::any::Any + Send),
        _: &wrapt_directory_api::MatchOverride,
    ) -> Result<(), DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn delete_match_override(
        &self,
        _: &mut (dyn std::any::Any + Send),
        _: uuid::Uuid,
    ) -> Result<(), DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn copy_rules(
        &self,
        _: &mut (dyn std::any::Any + Send),
        _: &wrapt_directory_api::RuleSet,
    ) -> Result<(), DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn rules_copy_needed(
        &self,
        _: &mut (dyn std::any::Any + Send),
    ) -> Result<bool, DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn place_identifiers(
        &self,
        _: &mut (dyn std::any::Any + Send),
        _: &[wrapt_directory_api::PlaceIdentifier],
    ) -> Result<u64, DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn forget_identifiers(
        &self,
        _: &mut (dyn std::any::Any + Send),
        _: &str,
        _: &[String],
    ) -> Result<(), DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn identified_after(
        &self,
        _: &mut (dyn std::any::Any + Send),
        _: &str,
        _: Option<uuid::Uuid>,
        _: i64,
    ) -> Result<Vec<wrapt_directory_api::IdentifiedEntity>, DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn identifier_values_after(
        &self,
        _: &mut (dyn std::any::Any + Send),
        _: &str,
        _: Option<&str>,
        _: i64,
    ) -> Result<Vec<String>, DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
    async fn write_attributes(
        &self,
        _: &mut (dyn std::any::Any + Send),
        _: uuid::Uuid,
        _: &BTreeMap<String, serde_json::Value>,
    ) -> Result<bool, DirectoryError> {
        Err(DirectoryError::Unavailable)
    }
}

// The reads handle is for the Directory's own consumers (later steps).
#[allow(dead_code)]
impl DirectoryHandles {
    fn bind(&self, platform: &Platform) {
        let _ = self.built.set(Built {
            reads: Arc::new(DirectoryReader::new(platform.db.clone())),
            writers: writers(platform),
        });
    }

    /// The write handle for `plugin`: `None` while the manifests give it no delegation of the
    /// Directory (it does not require it) or before the platform exists.
    pub(crate) fn writes_for(&self, plugin: &str) -> Option<Arc<dyn DirectoryWrites>> {
        let writer = self.built.get()?.writers.get(plugin).cloned()?;
        Some(Arc::new(writer))
    }

    /// The read handle (the Directory's own transactions), once the platform exists.
    pub(crate) fn reads(&self) -> Option<Arc<dyn DirectoryReads>> {
        self.built.get().map(|b| Arc::clone(&b.reads))
    }
}

/// When a caller reads the Directory instead of the CRM (DR4 design D1): the `directory` plugin
/// is enabled AND the Directory says it is ready (the back-fill is complete and the last full
/// drift run found nothing). Otherwise the caller keeps today's CRM path, so an existing
/// installation never gets a different answer while the back-fill has not finished.
///
/// One cheap single-row query per call and no cache: a batch operation asks once. Build it with
/// [`gate`] (it holds only the database pool and the plugin gate, so it is cheap to build
/// wherever the platform is at hand).
///
/// With the CRM purged there is nothing left to copy rules from, and a purge clears the CRM's
/// copied-rules marker that readiness needs; that marker is then waived (a completed back-fill and
/// a clean drift run are still required), so the callers that now create and read people through
/// the Directory keep working.
#[derive(Clone)]
pub struct DirectoryGate {
    reads: Arc<dyn DirectoryReads>,
    plugins: PluginGate,
}

impl DirectoryGate {
    /// Whether the Directory serves reads now. A readiness error is `false` (and logged): the
    /// caller falls back to the CRM.
    pub async fn serves(&self, cx: &wrapt_core::Ctx) -> bool {
        if !self.plugins.module_enabled(wrapt_directory_api::MODULE) {
            return false;
        }
        // A CRM purge deletes the copied rules and clears `rules_copied_at`; with no CRM left to
        // copy from, that one mark is waived (release R2). A copy that never
        // completed, or a drift run that never ran clean, still keeps the callers on their CRM path.
        let crm_purged = self.plugins.purged(wrapt_crm_api::MODULE);
        match self.reads.readiness(cx).await {
            Ok(readiness) => {
                readiness.ready
                    || (crm_purged
                        && readiness.backfill_completed_at.is_some()
                        && readiness.last_drift_full_at.is_some()
                        && readiness.last_drift_count == Some(0))
            }
            Err(error) => {
                tracing::warn!(%error, "directory: readiness unavailable; reading the CRM");
                false
            }
        }
    }
}

impl wrapt_analytics::DirectoryServes for DirectoryGate {
    fn serves<'a>(&'a self, cx: &'a wrapt_core::Ctx) -> futures_core::future::BoxFuture<'a, bool> {
        Box::pin(DirectoryGate::serves(self, cx))
    }
}

/// The shared gate of the Directory-backed caller reads, over the platform's database and plugin
/// gate.
#[must_use]
pub fn gate(p: &Platform) -> DirectoryGate {
    DirectoryGate {
        reads: Arc::new(DirectoryReader::new(p.db.clone())),
        plugins: p.plugin_gate.clone(),
    }
}

/// The Directory's base-row exports for the Analytics sync (DR4 task 6) over the platform handles,
/// mirroring [`super::crm::exports`]. They never reach the Inbox or the proposal gate.
/// `pepper` is `[analytics] email_pepper`.
#[must_use]
pub fn exports(
    p: &Platform,
    pepper: Option<Vec<u8>>,
) -> Arc<dyn wrapt_directory_api::DirectoryExports> {
    wrapt_directory::DirectoryExporter::build(p.db.clone(), p.clock.clone(), pepper)
}

/// The drift checker over the platform's database and the CRM's rows, for tests and tools.
#[must_use]
pub fn drift_checker(p: &Platform) -> wrapt_directory::DirectoryDrift {
    wrapt_directory::DirectoryDrift::new(p.db.clone(), Some(super::crm::mirror_source(p)))
}

/// Registers the Directory.
pub(crate) fn register(app: &mut AppBuilder, late: &super::lates::Lates) {
    // The Directory owns the `P` and `C` prefixes since release R2 (DR5b, ADR-0126 section 15)
    // and emits the `directory.*` events.
    app.module(wrapt_directory_api::MODULE, wrapt_directory::SCHEMA)
        .migrations(wrapt_directory::migrator_spec())
        .graph(wrapt_directory::module_graph())
        .events(wrapt_directory::module_events());
    // The peek, its candidates, the administrators' merge and undo (ADR-0126 section 13, DR5c) and
    // the fields of service plugins (section 7): the Directory's own routes, behind its plugin
    // gate.
    app.routes_with(|p| {
        wrapt_directory::routes(wrapt_directory::DirectoryHttp::new(
            wrapt_directory::DirectoryHttpDeps {
                db: p.db.clone(),
                access_module: resolve::resolver_config(p).access_module,
                plugins: Arc::new(PluginNames {
                    plugins: p.plugins.clone(),
                    clock: p.clock.clone(),
                }),
                extensions: Arc::new(InstalledExtensions {
                    plugins: p.plugins.clone(),
                }),
                sections: vec![super::revenue::billing_section(p)],
                merges: merges(p),
                events: p.events.clone(),
                graph: Some(p.graph.clone()),
                projects: Some(Arc::new(p.projects.clone())),
                backfills: sources::wired(p),
                jobs: p.late_jobs.clone(),
            },
        ))
    });
    // Each creation source, with its state, in the Record of Processing Activities.
    app.on_platform(|p| {
        p.privacy
            .bind_activities(Arc::new(wrapt_directory::SourceActivities::new(
                p.db.clone(),
                Arc::new(PluginNames {
                    plugins: p.plugins.clone(),
                    clock: p.clock.clone(),
                }),
                Arc::new(InstalledExtensions {
                    plugins: p.plugins.clone(),
                }),
            )));
    });
    // The earlier records of a creation source an administrator asked for (ADR-0126 section 6).
    app.job_kind_with(|p| {
        wrapt_directory::source_backfill_job(
            p.db.clone(),
            sources::wired(p),
            Arc::new(InstalledExtensions {
                plugins: p.plugins.clone(),
            }),
            p.clock.clone(),
        )
    });
    app.registry_source_with(|db| wrapt_directory::registry_source(db.clone()));
    // The people and company documents (ADR-0126 section 12): the Directory's rows plus the
    // CRM's facets, read through the CRM's port. The plugin gate tells the provider whether the
    // CRM's copy into the Directory can run, which it waits for only then.
    let plugins: Arc<dyn wrapt_plugins_api::ModuleProbe> = Arc::new(app.plugin_gate.clone());
    app.search_provider_with(move |db| {
        wrapt_directory::search_provider(
            db.clone(),
            Some(wrapt_crm::search_facets(db.clone())),
            plugins,
        )
    });
    // The drift checker (DR3): reads the CRM through its port and never repairs. The plugin gate
    // holds it while the CRM is not enabled (`JOB_NEEDS`).
    app.job_kind_with(|p| {
        // The purge handler (ADR-0126 section 11): the platform's plugin purges call it for
        // `directory`.
        p.plugin_purges.register(Arc::new(
            wrapt_directory::DirectoryPluginPurge::new(
                p.db.clone(),
                p.late_jobs.clone(),
                p.clock.clone(),
            )
            // The Analytics-owned cleanup of the Directory-derived ClickHouse dimensions
            // (ADR-0126 section 14), like the CRM's `crm_dimensions_purge`.
            .with_dimensions(wrapt_analytics::directory_dimensions_purge(
                super::analytics::deps(p),
            ))
            // The graph entities the Directory owns, its undelivered events and its search
            // documents (module `directory`).
            .with_platform(
                p.graph.clone(),
                p.events.clone(),
                Arc::new(wrapt_search::Search::new(wrapt_search::SearchDeps {
                    db: p.db.clone(),
                    graph: p.graph.clone(),
                    projects: None,
                })),
            ),
        ));
        // What a plugin that runs as its own service added goes with its purge.
        p.plugin_purges.register_for_service_plugins(Arc::new(
            wrapt_directory::DirectoryServicePluginPurge::new(p.db.clone(), p.graph.clone()),
        ));
        // The purge fence is cleared when the plugin is enabled again; the gate opens after it.
        let (db, clock) = (p.db.clone(), p.clock.clone());
        p.plugin_gate.on_enable(
            wrapt_directory_api::MODULE,
            Arc::new(move |started| {
                let (db, clock) = (db.clone(), clock.clone());
                Box::pin(async move {
                    let cx = wrapt_core::Ctx::system("directory.enable", clock);
                    // Only a fence set before this enable began: a later purge keeps it.
                    wrapt_directory::clear_purge_fence_before(&db, &cx, started).await
                })
            }),
        );
        wrapt_directory::drift_check_job(
            p.db.clone(),
            Some(super::crm::mirror_source(p)),
            p.clock.clone(),
        )
    });
    for schedule in wrapt_directory::drift_check_schedules() {
        app.schedule(schedule);
    }
    // The C15 handler runs in every plugin state; the subject resolver (`expand`) is implemented
    // but not registered (it would add person references to every request).
    app.privacy_with(|p: &Platform| {
        wrapt_directory::privacy_entry(
            wrapt_directory::DirectoryPrivacyHandler::new(p.db.clone())
                .with_graph(p.graph.clone())
                .with_person_trash_days(p.retention.crm_person_trash_days),
        )
    });
    let handles = DirectoryHandles::default();
    late.directory.set(handles.clone());
    app.on_platform(move |platform| handles.bind(platform));
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::collections::{BTreeMap, BTreeSet};

    use wrapt_db::Schema;
    use wrapt_plugins::{CatalogEntry, PluginCatalog};

    use super::{DirectoryHandles, writers_of};
    use crate::services::plugin_delegations::PluginDelegations;

    fn entry(id: &str, requires: &[&str], foundation: bool) -> CatalogEntry {
        CatalogEntry {
            id: id.to_owned(),
            name: id.to_owned(),
            removable: true,
            core: false,
            requires: requires.iter().map(|s| (*s).to_owned()).collect(),
            ranges: BTreeMap::new(),
            key_prefixes: BTreeSet::new(),
            opt_in: false,
            manifest: None,
            foundation,
            optional: BTreeSet::new(),
            native: true,
        }
    }

    fn delegations() -> PluginDelegations {
        let catalog = PluginCatalog::new([
            entry("directory", &[], true),
            entry("req", &["directory"], false),
            entry("plain", &[], false),
        ]);
        let schemas: BTreeMap<String, Vec<Schema>> = [
            ("directory", "directory"),
            ("req", "fx_req"),
            ("plain", "fx_plain"),
        ]
        .into_iter()
        .map(|(plugin, schema)| (plugin.to_owned(), vec![Schema::parse(schema).unwrap()]))
        .collect();
        PluginDelegations::new(&catalog, &schemas)
    }

    #[test]
    fn a_declared_pair_yields_a_writer_and_an_undeclared_one_none() {
        let graph = wrapt_graph::Graph::new(wrapt_graph::GraphRegistry::builder().build().unwrap());
        let events = wrapt_events::Events::builder().build().unwrap();
        let resolver = wrapt_directory::ResolverConfig {
            access_module: "crm".to_owned(),
            instance_project: uuid::Uuid::nil(),
            workspace_domains: Vec::new(),
            erased: Vec::new(),
            creation_erased: Vec::new(),
        };
        let writers = writers_of(&delegations(), &graph, &events, &resolver);
        assert_eq!(writers.keys().collect::<Vec<_>>(), ["req"]);
        assert!(!writers.contains_key("plain"));
    }

    #[test]
    fn handles_are_empty_before_the_platform_exists() {
        let handles = DirectoryHandles::default();
        assert!(handles.writes_for("crm").is_none());
        assert!(handles.reads().is_none());
    }
}
