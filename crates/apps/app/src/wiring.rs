//! [`build`] and [`build_with`]: pools, registrations and the platform handles (plan D4, D6, D7).

use std::collections::HashMap;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use sqlx::PgPool;
use sqlx::postgres::PgConnectOptions;
use wrapt_clickhouse::migrate::SchemaSpec;
use wrapt_clickhouse::{ClickHouse, ClickHouseConfig, Databases};
use wrapt_core::Ctx;
use wrapt_core::time::{Clock, SystemClock};
use wrapt_db::migrate::MigrationPlan;
use wrapt_db::{Db, Schema};
use wrapt_egress_api::EgressDirectory;
use wrapt_events::Events;
use wrapt_events::audit::{AuditWriter, AuditWriterConfig};
use wrapt_files::{BucketSetup, FilesBackend, FilesConfig, ObjectStore, S3Store, UnavailableStore};
use wrapt_files_api::AttachmentPolicy;
use wrapt_graph::{Graph, GraphRegistry, OutboxSink, RegistrySource};
use wrapt_http::HttpConfig;
use wrapt_identity::{Identity, IdentityDeps, RuntimeEnv, guard};
use wrapt_jobs::Jobs;
use wrapt_mail::{Mail, Transport};
use wrapt_mcp::{Fetcher, HttpFetcher, InternetDeps, PlatformDeps, SearchBackend, ToolRegistry};
use wrapt_settings::{Settings, SettingsConfig, SettingsRegistry};

use crate::actor::IdentityActorGuard;
use crate::audit::AuditSink;
use crate::builder::{AppBuilder, KindSource, ModuleInfo, PLATFORM_ORIGIN, RouteFactory};
use crate::config::{
    AnalyticsConfig, AppConfig, ConsoleConfig, EnvironmentConfig, LoopsConfig, ReleaseConfig,
    RevenueConfig, ServerConfig, WorkerSection,
};
use crate::relocation::StorageInventory;
use crate::{AiHandle, BuildError, modules, platform, services};

/// Which kind of process is being built. It sizes the pool (`wrapt_db::ProcessKind`) and
/// tells identity whether the process has a listener.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessRole {
    /// The HTTP server.
    Server,
    /// A worker: no HTTP listener, so identity is built with no listener.
    Worker,
}

impl ProcessRole {
    pub(crate) fn kind(self) -> wrapt_db::ProcessKind {
        match self {
            Self::Server => wrapt_db::ProcessKind::Server,
            Self::Worker => wrapt_db::ProcessKind::Worker,
        }
    }
}

/// The platform's view of the `files` service (plan D13): the store and the `[files]`
/// configuration. When no `[files.s3]` resolved, or the store could not be reached at startup,
/// the store is an [`UnavailableStore`] and every files operation answers `503`.
#[derive(Clone)]
pub struct FilesHandle {
    /// The object store, or the unavailable one.
    pub store: Arc<dyn ObjectStore>,
    /// The `[files]` configuration (defaults with the prefix `wrapt` when the section is
    /// absent).
    pub config: Arc<FilesConfig>,
    /// A scripted ffmpeg toolchain injected by tests; `None` builds the configured one.
    pub media_toolchain: Option<Arc<dyn wrapt_files::media::MediaToolchain>>,
    /// The local-disk store and its blob listener, when `backend = "local"` (OS3c D7); `None`
    /// for S3, an injected store and disabled files.
    pub local_blob: Option<LocalBlob>,
    /// Every bucket a service of this app owns, registered when the service is built, whatever
    /// the provisioning says (the move's inventory, OV4f D4).
    pub inventory: StorageInventory,
}

/// The local-disk store of a build and the address its blob listener binds (OS3c D5, D7).
#[derive(Clone)]
pub struct LocalBlob {
    /// The store, shared with [`FilesHandle::store`].
    pub store: Arc<wrapt_files::LocalDiskStore>,
    /// `[files.local] blob_listen`.
    pub listen: std::net::SocketAddr,
}

impl std::fmt::Debug for FilesHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FilesHandle")
            .field("available", &self.store.is_available())
            .field("bucket", &self.config.bucket())
            .field("local_blob", &self.local_blob.as_ref().map(|b| b.listen))
            .finish_non_exhaustive()
    }
}

/// The owner modules' attachment policies: of the modules in this build, and of installed plugins.
pub struct AttachmentPolicies {
    built_in: HashMap<String, Arc<dyn AttachmentPolicy>>,
    installed: std::sync::OnceLock<wrapt_plugins::WeakPrograms>,
}

impl AttachmentPolicies {
    /// The modules of this build that have one.
    pub fn built_in(&self) -> impl Iterator<Item = &str> {
        self.built_in.keys().map(String::as_str)
    }

    /// Lets the policies of installed plugins be found. The first call wins.
    pub(crate) fn attach_installed(&self, programs: wrapt_plugins::WeakPrograms) {
        let _ = self.installed.set(programs);
    }
}

impl wrapt_files_api::AttachmentPolicies for AttachmentPolicies {
    fn policy_of(&self, module: &str) -> Option<Arc<dyn AttachmentPolicy>> {
        self.built_in.policy_of(module).or_else(|| {
            let programs = self.installed.get()?.upgrade()?;
            programs.attachment_policy(module)
        })
    }
}

/// The `[threads]` and `[runners]` configuration the Threads module reads. It derefs to
/// [`wrapt_config::ThreadsConfig`], so `[threads]` reads are unchanged.
pub struct ThreadsStatic {
    pub threads: wrapt_config::ThreadsConfig,
    pub runners: wrapt_config::RunnersConfig,
    /// The managed local runner's seam (OV2): `serve` binds its supervisor.
    pub local_runner: Arc<crate::local_runner::AppLocalRunner>,
    /// The Lima runner's seam (OV4i): `serve` binds its supervisor.
    pub lima_runner: Arc<crate::lima_runner::AppLimaRunner>,
    /// The pairing runtime every `ThreadsDeps` of this process shares (OV4c): the link hub attaches
    /// to it, so the upgrade route and the pairing code paths must all see the same one. Built on
    /// first use from the settings.
    pub pairing_runtime: std::sync::OnceLock<Arc<wrapt_threads::runner::pairing::PairingRuntime>>,
    /// The port a laptop server's firewall opens and Wrapt dials (OV4d2): the pairing port, not
    /// a configuration key. Only a test that runs the machine end on loopback changes it
    /// (`Overrides::pairing_join_port`).
    pub join_port: u16,
}

impl std::ops::Deref for ThreadsStatic {
    type Target = wrapt_config::ThreadsConfig;
    fn deref(&self) -> &Self::Target {
        &self.threads
    }
}

/// What the registrations' factories get once the handles exist (plan D4).
///
/// `Jobs` is built last from every kind, so it is not here. Mail binds a weak jobs handle
/// immediately afterwards, allowing callers and handlers to enqueue without a reference cycle.
#[derive(Clone)]
pub struct Platform {
    /// The application pool.
    pub db: Db,
    /// The instance mode of this process and its admission barrier (OV4f, plan D2).
    pub mode: wrapt_relocation::mode::ModeWatcher,
    /// The collaboration runtimes of this process (Notes, Boards), which the move's freeze closes.
    pub collab: crate::relocation::CollabRuntimes,
    /// The keys this process was built with (their values stay in memory; the move's key
    /// registry reads them).
    pub keys: crate::relocation::keys::KeyValues,
    /// `[relocation]`: the seal key, the Postgres tools and the freeze timeout of a move.
    pub relocation: Arc<wrapt_relocation::RelocationConfig>,
    /// `[retention]`: the retention horizons in days, 0 keeping the rows (retention plan D8).
    pub retention: Arc<wrapt_config::RetentionConfig>,
    /// The seams of the move's target side: the restart request, the restore pipeline and the
    /// emptying (Group D2 installs the real ones; tests inject their own).
    pub move_hooks: Arc<crate::relocation::MoveHooks>,
    /// What the source driver reads from the composed app: the plan's schemas, the embedded
    /// migration versions and the migrator credentials. Set once at the end of the build.
    pub move_env: Arc<std::sync::OnceLock<crate::relocation::source::MoveEnv>>,
    /// The source steps running in this process (one per attempt).
    pub move_runs: crate::relocation::source::Runs,
    /// A lazy pool on the migrator credentials, for `events.partitions` (DDL). It connects on
    /// first use, so a process that never runs that job never uses the credentials.
    pub ddl: PgPool,
    /// The clock every time comes from.
    pub clock: Arc<dyn Clock>,
    /// The events handle (every `ModuleEvents` and consumer registered).
    pub events: Events,
    /// The graph handle, whose events go to the outbox.
    pub graph: Graph,
    /// The identity handle.
    pub identity: Identity,
    /// The projects registry (ADR-0112): also identity's projects provider, and the directory
    /// and adoption gate modules reach through their `-api` crate.
    pub projects: wrapt_projects::Projects,
    /// The plugins service (ADR-0115): install state, enable, disable, remove, purge.
    pub plugins: wrapt_plugins::Plugins,
    /// The delegations the manifests allow (ADR-0126 section 2): one per native plugin and
    /// foundation it requires or names optional. The foundation's adapter turns them into
    /// handles for the dependents' adapters.
    pub(crate) delegations: Arc<crate::services::plugin_delegations::PluginDelegations>,
    /// The runtime gate over the plugin states (ADR-0115 section 7).
    pub plugin_gate: crate::plugin_gate::PluginGate,
    /// The purge handlers plugins register (`PluginPurge`, plan PL1b amendment A4).
    pub plugin_purges: wrapt_plugins_api::PluginPurges,
    /// The runtime onboarding steps of the enabled content plugins (PL6): a content sink, and
    /// the shell's `StepSource`.
    pub(crate) content_steps: Arc<crate::services::plugins::ContentSteps>,
    /// The typed runtime settings and feature gates (defaults until startup loads overrides).
    pub settings: Settings,
    /// The mail service, bound to jobs once the registry is built.
    pub mail: Mail,
    /// Bound to the jobs registry right after it is built; for module consumers and jobs that
    /// enqueue.
    pub late_jobs: wrapt_jobs::LateJobs,
    /// Every registered `RegistrySource`.
    pub registry_sources: Vec<Arc<dyn RegistrySource>>,
    /// Every registered search provider (ADR-0011): the indexer consumer and the backfill job
    /// read them.
    pub search_providers: wrapt_search::Providers,
    /// The effective time-zone cache, shared by the Tasks resolver and the shell's preference
    /// updates.
    pub zone_cache: wrapt_shell::ZoneCache,
    /// The registered demo triples (OS6f), in registration order; [`crate::demo`] orders them.
    pub(crate) demo: Arc<Vec<(String, crate::demo::DemoSeeder)>>,
    /// The host facts behind the environment check (OV1 A3): tool probes, container and root.
    pub host_facts: Arc<crate::host_facts::HostFacts>,
    /// The environment name (`WRAPT_ENV`).
    pub env_name: String,
    /// `[server]`.
    pub server: ServerConfig,
    /// `[http]`.
    pub http: HttpConfig,
    /// `[release]`.
    pub release: ReleaseConfig,
    /// `[web]`: the built web app this process serves, if any (OS3b).
    pub web: crate::config::WebConfig,
    /// `[environment]`.
    pub environment: EnvironmentConfig,
    /// The files store and configuration.
    pub files: FilesHandle,
    /// The analytics store, when `[clickhouse]` resolves to a URL (built without IO; the first
    /// call shows an unreachable server). Carries the database names the registered schemas
    /// use.
    pub clickhouse: Option<ClickHouse>,
    /// In-product model access and the built-in web-search backend.
    pub ai: AiHandle,
    /// The attachment policies the modules registered (`AppBuilder::attachment_policy`).
    pub attachment_policies: Arc<AttachmentPolicies>,
    /// Asks the sockets of a user to re-authenticate now: the server's realtime identity hook
    /// sends on it for `identity.*` feed items (plan WK2a D24), and the projects registry when a
    /// membership changes or a module is switched in a project. Shared by every clone.
    pub user_recheck: wrapt_realtime::handshake::RecheckBus,
    /// The egress directory: the composite of every provider registered with
    /// `AppBuilder::egress_directory` (empty when none is). The internal sandbox routes and, in a
    /// later group, `internet.fetch` read it.
    pub egress: Arc<dyn EgressDirectory>,
    /// `[loops]`: the Loops module's static configuration.
    pub loops: LoopsConfig,
    /// `[analytics]`: the analytics module's static configuration.
    pub analytics: AnalyticsConfig,
    /// `[revenue]`: the Revenue module's static configuration.
    pub revenue: RevenueConfig,
    /// The analytics archive reader (plan DT3 D3), when a files store is available.
    #[cfg(feature = "bundled-plugins")]
    pub analytics_archive: Option<Arc<dyn wrapt_analytics::ArchiveReader>>,
    /// Whether this server receives visits, known once it serves (ADR-0133).
    #[cfg(feature = "bundled-plugins")]
    pub collector: crate::collector::StatusCell,
    /// `[threads]` and `[runners]`: the Threads module's static configuration (the seat key is a
    /// `Secret`; `[runners]` is read only from the server's file, nothing writes it). One `Arc`
    /// for both keeps `Platform`, which every test fixture future holds, the size it was.
    pub threads: Arc<ThreadsStatic>,
    /// The late handle to the Loops service that Threads reports loop-run endings through
    /// (`LoopsService::sandbox_finished`, AG6d D8). The Threads adapter shares it with every
    /// `ThreadsDeps`; the Loops adapter binds it where it builds the Loops service.
    pub loops_link: wrapt_threads::LoopsLink,
    /// The late handle to the shell's Inbox that Threads resolves a removed bucket's alert
    /// through; the shell adapter binds it where it builds the Inbox service.
    pub inbox_link: wrapt_threads::InboxLink,
    /// The late handle to the Threads services the first-invite checklist reads (runners and who
    /// pays); the Threads adapter fills it when it builds its routes (OV5d).
    pub threads_late: wrapt_threads::LateThreads,
    /// Meetings' handle to the shell's Inbox service (ends the calendar prompt).
    #[cfg(feature = "bundled-plugins")]
    pub meetings_inbox: wrapt_meetings::InboxLink,
    /// Meetings' handle to the CRM's matching service and meetings feed. The CRM registers after
    /// Meetings, so the CRM adapter binds it where it builds the CRM (CC3 D6).
    #[cfg(feature = "bundled-plugins")]
    pub meetings_crm: wrapt_meetings::CrmLink,
    /// Meetings' handle to the shell's proposal service (C8): the write tools submit through it.
    /// The shell adapter binds it where it builds the proposal service.
    #[cfg(feature = "bundled-plugins")]
    pub meetings_proposals: wrapt_meetings::ProposalLink,
    /// The producer handle of the realtime channel streams, filled when the server's realtime
    /// layer is built; empty in the worker role. Threads publishes committed chat events and
    /// deltas through it (plan AG6a D5).
    pub streams: crate::realtime::LateStreams,
    /// The gateway's tools for in-process callers (AG7 D9): the same pipeline as `POST /mcp`
    /// (visibility, validation, data classes, write policy, deadline, budget, audit) without HTTP.
    /// Server and worker processes both have it.
    pub tools: Arc<dyn wrapt_mcp_api::ToolInvoker>,
    /// `[console]`: the gateway accounts authorized on the sandbox listener.
    pub console: ConsoleConfig,
    /// `[sandbox] egress_accounts`: the egress tier's service accounts on the sandbox listener.
    pub sandbox_egress_accounts: Arc<[uuid::Uuid]>,
    /// The terminal the server runs itself (`[console] managed`), when this installation has it.
    pub terminal: Option<crate::terminal::Terminal>,
    /// Core console service over the registered Threads access seam.
    pub console_service: wrapt_console::ConsoleService,
    /// The integrations service (ADR-0015): connections to external providers. Threads takes
    /// [`github_repo_access`](Platform::github_repo_access), Tasks [`github_api`](Platform::github_api).
    pub integrations: wrapt_integrations::Integrations,
    /// The privacy service (ADR-0019): requests, tombstones, the retention sweeper, legal holds.
    /// Adapters hand it to modules as `Arc<dyn PrivacyService>` (re-ingestion checks through
    /// `is_tombstoned`, hold checks through `held`, consent through `record_consent`).
    pub privacy: wrapt_privacy::Privacy,
    /// The GitHub App connector, when this server has a usable App key.
    pub(crate) github: Option<Arc<wrapt_integrations_github::GithubConnector>>,
    /// The Google Calendar connector, when this server has an OAuth client.
    pub(crate) google: Option<Arc<wrapt_integrations_google::GoogleConnector>>,
    /// The DigitalOcean connector, for [`cloud_servers`](Platform::cloud_servers).
    pub(crate) digitalocean: Option<Arc<wrapt_integrations_digitalocean::DigitalOceanConnector>>,
    /// The connectors only our own plugins read: Granola, Zoom, Stripe and the ad networks.
    #[cfg(feature = "bundled-plugins")]
    pub(crate) providers: services::plugin_providers::PluginProviders,
}

impl std::fmt::Debug for Platform {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Platform")
            .field("env_name", &self.env_name)
            .field("events", &self.events)
            .field("graph", &self.graph)
            .field("identity", &self.identity)
            .finish_non_exhaustive()
    }
}

/// A composed application: the handles, the migration plan and the registered modules.
pub struct App {
    /// The handles.
    pub platform: Box<Platform>,
    /// The jobs handle (every kind, queue and schedule registered).
    pub jobs: Jobs,
    /// The declared-order migration plan.
    pub plan: MigrationPlan,
    /// The registered ClickHouse schemas in registration order (`migrate` runs them, the startup
    /// check compares them with their ledgers).
    pub clickhouse_schemas: Vec<SchemaSpec>,
    /// The registered modules.
    pub modules: Vec<ModuleInfo>,
    /// The registered platform services (`files`, `ai`): in the grant checks, not in `modules`.
    pub services: Vec<ModuleInfo>,
    /// What kind of process this was built for.
    pub role: ProcessRole,
    /// `[worker]`.
    pub worker: WorkerSection,
    /// `[relocation]`: moving this instance to another server.
    pub relocation: Arc<wrapt_relocation::RelocationConfig>,

    pub(crate) routes: Vec<(String, RouteFactory)>,
    pub(crate) internal_routes: Vec<(String, crate::builder::InternalRouteFactory)>,
    pub(crate) seeders: Vec<(String, crate::builder::Seeder)>,
    pub(crate) extensions: Vec<(String, String, crate::builder::ExtensionFactory)>,
    /// The MCP tools the router serves (server role only; a worker uses the same registry
    /// through `Platform::tools`).
    pub(crate) mcp_registry: Option<Arc<ToolRegistry>>,
    /// The registered agent alarm (`AppBuilder::agent_alarm`), for the MCP gateway's config.
    pub(crate) agent_alarm: Option<Arc<dyn wrapt_core::alarm::AgentAlarm>>,
    /// The registered run tool gate (`AppBuilder::run_tool_gate`), for the MCP gateway's config.
    pub(crate) run_tool_gate: Option<Arc<dyn wrapt_mcp_api::RunToolGate>>,
    /// The realtime collections the modules registered (server role).
    pub(crate) collections: Vec<wrapt_realtime::CollectionSpec>,
    activity_notifier: Arc<crate::realtime::DeferredNotifier>,
    /// The asynchronous audit writer of the MCP gateway and the in-process invoker. Its task is spawned
    /// by [`build_with`] and ends when the last handle drops; [`App::flush_audit`] drains it.
    pub(crate) audit_writer: Option<Arc<AuditWriter>>,
    /// The proposal kinds with a registered handler (the plugin registrations report).
    pub(crate) review_kinds: Vec<&'static str>,
    /// Each registered consumer's name and filter (the plugin registrations report).
    pub(crate) consumer_filters: Vec<(&'static str, wrapt_events::EventFilter)>,
    migrator: Box<PgConnectOptions>,
    migrator_url: wrapt_config::Secret,
}

impl std::fmt::Debug for App {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("App")
            .field("role", &self.role)
            .field("modules", &self.modules)
            .field("jobs", &self.jobs)
            .finish_non_exhaustive()
    }
}

impl Platform {
    /// Loads the plugin states into the gate before the process serves. A failure leaves every
    /// plugin gated until a later load succeeds and is logged (the periodic refresh retries): a
    /// disabled plugin never runs on a missing answer. Finishes the enable of a plugin that a
    /// stopped process left with its purge fence.
    pub async fn load_plugin_states(&self) {
        // Without the row the official marketplace is there as well. Installing from it needs the
        // row, and a refresh writes it too.
        let cx = Ctx::system("plugins.start", self.clock.clone());
        if let Err(error) = self.plugins.write_official(&cx).await {
            tracing::warn!(%error, "the official marketplace could not be written");
        }
        self.plugin_gate.deny_until_loaded();
        let started = SystemClock.now();
        match self.plugin_gate.refresh(&self.plugins).await {
            Ok(()) => {
                let cx = Ctx::system("plugins.start", self.clock.clone());
                match wrapt_plugin_db::fenced(&self.db, &cx).await {
                    Ok(fenced) => self.plugin_gate.finish_enables(&fenced, started).await,
                    Err(error) => tracing::warn!(%error, "the purge fences could not be read"),
                }
            }
            Err(error) => tracing::warn!(%error, "the plugin states could not be loaded"),
        }
        self.sync_content().await;
    }
}

impl Platform {
    /// Writes the company onboarding defaults once (OS6e, D2): the first start of an instance
    /// that already has a person makes `google` required; a fresh instance stays
    /// all-optional. Idempotent.
    ///
    /// # Errors
    /// A storage failure. Start-up must not serve on it: an empty policy table reads as
    /// all-optional, so people would skip the company's required steps; the next start retries.
    pub async fn backfill_onboarding_policy(&self) -> Result<(), String> {
        let has_people = self
            .identity
            .has_people()
            .await
            .map_err(|e| format!("the onboarding policy backfill failed: {e}"))?;
        let wrote =
            wrapt_shell::backfill_onboarding_policy(&self.db, self.clock.clone(), has_people)
                .await
                .map_err(|e| format!("the onboarding policy backfill failed: {e}"))?;
        if wrote {
            tracing::info!("onboarding policy: company defaults written");
        }
        Ok(())
    }
}

impl Platform {
    /// The runtime onboarding steps of the enabled content plugins: what
    /// the checklist, the policy backfill and the Users list's progress read.
    #[must_use]
    pub fn step_source(&self) -> Arc<dyn wrapt_shell::StepSource> {
        self.content_steps.clone()
    }
}

impl App {
    /// The schemas of the registered modules and platform services, modules first (the grant
    /// checks' input).
    #[must_use]
    pub fn module_schemas(&self) -> Vec<Schema> {
        self.modules
            .iter()
            .chain(&self.services)
            .map(|m| m.schema.clone())
            .collect()
    }

    /// The schemas whose roles enqueue jobs: [`Self::module_schemas`] without the projects
    /// registry, the plugins service and the relocation service, which enqueue nothing and hold
    /// no `jobs` grants (least privilege).
    #[must_use]
    pub fn job_enqueuer_schemas(&self) -> Vec<Schema> {
        self.module_schemas()
            .into_iter()
            .filter(|s| {
                *s != wrapt_projects::SCHEMA
                    && *s != wrapt_plugins::SCHEMA
                    && *s != wrapt_relocation::SCHEMA
            })
            .collect()
    }

    /// The ids of the registered modules.
    #[must_use]
    pub fn module_ids(&self) -> Vec<&str> {
        self.modules.iter().map(|m| m.id.as_str()).collect()
    }

    /// Connection options of the migrator credentials, for the `migrate` step.
    #[must_use]
    pub fn migrator_options(&self) -> &PgConnectOptions {
        &self.migrator
    }

    /// The migrator credentials as a URL, for the move's `pg_dump` and `pg_restore` (they reach
    /// the child only through its environment).
    #[must_use]
    pub fn migrator_url(&self) -> &wrapt_config::Secret {
        &self.migrator_url
    }

    /// Writes the MCP audit records queued so far and waits for them. `serve` calls it after the
    /// listeners (or, in the worker, the tasks) have drained, so the last records are not lost.
    pub async fn flush_audit(&self) {
        if let Some(writer) = &self.audit_writer {
            writer.flush().await;
        }
    }

    /// Installs the notifier the activity consumer calls after it commits entries (a
    /// `wrapt_realtime::Notifier` over a broadcaster), so timelines update live. The events were
    /// built before any broadcaster could exist, so this is the one place it is set; the worker's
    /// tasks call it. A second call replaces the first.
    pub fn install_activity_notifier(&self, notifier: Arc<dyn wrapt_events::ActivityNotifier>) {
        self.activity_notifier.install(notifier);
    }

    /// Builds the server extensions the modules registered ([`AppBuilder::server_extension_with`]).
    /// A worker-role app has none: extensions belong to the process that serves HTTP.
    #[must_use]
    pub fn server_extensions(&self) -> Vec<crate::ServerExtension> {
        if self.role != ProcessRole::Server {
            return Vec::new();
        }
        self.extensions
            .iter()
            .map(|(_, origin, factory)| {
                let mut extension = factory(&self.platform);
                // The mount answers 404 while the owning plugin is not enabled (A6).
                extension.router = self
                    .platform
                    .plugin_gate
                    .guard_router(extension.router, origin);
                extension
            })
            .collect()
    }

    /// The job actor hook over identity.
    #[must_use]
    pub fn actor_guard(&self) -> IdentityActorGuard {
        IdentityActorGuard::new(self.platform.identity.clone())
    }
}

/// What a module must register besides its graph and schema (ADR-0002 enforcement 5, plan D9):
/// a `RegistrySource` for every module whose graph declares prefixes, and a migrator for every
/// registered module's schema.
fn registration_problems(
    modules: &[&ModuleInfo],
    graphs: &[wrapt_graph::ModuleGraph],
    sources: &[Arc<dyn RegistrySource>],
    migrations: &[wrapt_db::migrate::MigratorSpec],
) -> Vec<String> {
    let mut problems = Vec::new();
    for graph in graphs.iter().filter(|g| !g.prefixes.is_empty()) {
        if !sources.iter().any(|s| s.module() == graph.module) {
            problems.push(format!(
                "module `{}` registers prefixes but no RegistrySource with module `{}`: add \
                 `registry_source` or `registry_source_with` to its adapter (the graph \
                 consistency job compares its rows with the registry)",
                graph.module, graph.module
            ));
        }
    }
    for module in modules.iter().copied() {
        if !migrations.iter().any(|m| m.schema() == &module.schema) {
            problems.push(format!(
                "module `{}` has no migrator for its schema `{}`: add `migrations(migrator_spec())` \
                 to its adapter",
                module.id,
                module.schema.name()
            ));
        }
    }
    problems
}

/// A registration made after the platform's and the modules': an adapter function in the shape
/// of `src/modules/<m>.rs`.
pub type Registration = Box<dyn FnOnce(&mut AppBuilder)>;

/// Test and tooling inputs for [`build_with`]: pools, a clock and extra registrations.
#[derive(Default)]
pub struct Overrides {
    /// Use this pool instead of opening `[db]`.
    pub db: Option<Db>,
    /// Use this pool for DDL instead of a lazy one on the migrator credentials.
    pub ddl: Option<PgPool>,
    /// Use this clock instead of the system clock.
    pub clock: Option<Arc<dyn Clock>>,
    /// Use this store and `[files]` configuration instead of the one `[files]` describes
    /// (tests inject a `MemoryStore` or a Garage store with a random bucket prefix). No attachment
    /// bucket is created for an injected store; AI logs follow `create_buckets` in development.
    pub files: Option<(Arc<dyn ObjectStore>, FilesConfig)>,
    /// Use this ffmpeg toolchain for media packaging instead of the one `[files.media]` describes
    /// (tests inject `wrapt_files::media::fake::FakeToolchain`).
    pub media_toolchain: Option<Arc<dyn wrapt_files::media::MediaToolchain>>,
    /// Use this ClickHouse handle instead of building one from `[clickhouse]` (tests inject one
    /// with prefixed databases: the handle carries its `Databases`).
    pub clickhouse: Option<ClickHouse>,
    /// Use this transport when mail is enabled instead of building one from `[mail]`.
    pub mail_transport: Option<Arc<dyn Transport>>,
    /// Use this fetcher for `internet.fetch` instead of the production in-process one (tests
    /// reach local upstreams through the address guard's test-only exemption).
    pub internet_fetcher: Option<Arc<dyn Fetcher>>,
    /// Overrides the configured AI backend of `internet.search` (also works without an AI key).
    pub search_backend: Option<Arc<dyn SearchBackend>>,
    /// Use these host facts for the environment check instead of the real machine (tests inject
    /// a fake executor and file system).
    pub host_facts: Option<Arc<crate::host_facts::HostFacts>>,
    /// The seams of the move's target side (restart request, restore pipeline, emptying); the
    /// defaults ask for no restart, record the restore call and empty nothing.
    pub move_hooks: Option<Arc<crate::relocation::MoveHooks>>,
    /// Start the terminal's gateway this way instead of as the program beside the server.
    pub terminal: Option<crate::terminal::Start>,
    /// Use this port as the join port of laptop servers (the one their firewall opens and Wrapt
    /// dials) instead of the pairing port (tests run the machine end on an ephemeral port).
    pub pairing_join_port: Option<u16>,
    /// Use this official marketplace instead of the one the build has (tests bring their own keys).
    pub official_marketplace: Option<wrapt_plugins::OfficialMarketplace>,
    /// Registrations made after the platform's and the modules': the way tests register the
    /// fixture modules through adapters.
    pub extra: Vec<Registration>,
}

impl std::fmt::Debug for Overrides {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Overrides")
            .field("db", &self.db.is_some())
            .field("ddl", &self.ddl.is_some())
            .field("clock", &self.clock.is_some())
            .field("files", &self.files.is_some())
            .field("media_toolchain", &self.media_toolchain.is_some())
            .field("clickhouse", &self.clickhouse.is_some())
            .field("mail_transport", &self.mail_transport.is_some())
            .field("internet_fetcher", &self.internet_fetcher.is_some())
            .field("search_backend", &self.search_backend.is_some())
            .field("host_facts", &self.host_facts.is_some())
            .field("move_hooks", &self.move_hooks.is_some())
            .field("terminal", &self.terminal.is_some())
            .field("pairing_join_port", &self.pairing_join_port)
            .field("extra", &self.extra.len())
            .finish()
    }
}

/// Builds the application for `role`: opens the pools from `config` and composes everything.
///
/// # Errors
/// [`BuildError`]: a pool that cannot open, a registration collision, an invalid registry, or
/// identity refusing to start.
pub async fn build(config: AppConfig, role: ProcessRole) -> Result<App, BuildError> {
    build_with(config, role, Overrides::default()).await
}

/// [`build`] with injected pools, clock and extra registrations.
///
/// # Errors
/// As [`build`].
pub async fn build_with(
    config: AppConfig,
    role: ProcessRole,
    overrides: Overrides,
) -> Result<App, BuildError> {
    // Keep the startup state machine out of every caller's async stack frame.
    Box::pin(compose(config, role, overrides)).await
}

async fn compose(
    config: AppConfig,
    role: ProcessRole,
    overrides: Overrides,
) -> Result<App, BuildError> {
    let env_name = config.env_name().to_owned();
    let loaded_from = config.loaded_from().clone();
    let key_values = crate::relocation::keys::KeyValues::from_config(&config);
    let local_files_dir = config
        .files
        .as_ref()
        .and_then(|files| files.local.as_ref())
        .map(|local| std::path::PathBuf::from(&local.dir));
    let migrator = PgConnectOptions::from_str(config.migrator_url().expose()).map_err(|_| {
        wrapt_db::DbError::Config {
            reason: "the migrator URL cannot be parsed",
        }
    })?;
    let migrator_url = wrapt_config::Secret::new(config.migrator_url().expose().to_owned());
    let AppConfig {
        server,
        http,
        db: db_config,
        identity,
        mail,
        ai: ai_config,
        worker,
        release,
        environment,
        files: files_config,
        clickhouse: clickhouse_config,
        sandbox,
        threads,
        runners,
        loops,
        analytics,
        revenue,
        console,
        integrations,
        privacy: privacy_config,
        web,
        relocation: relocation_config,
        retention,
        ..
    } = config;
    let relocation_config = Arc::new(relocation_config);
    let retention = Arc::new(retention);
    let public_origin = identity.public_origin.clone();

    // Pools.
    let clock: Arc<dyn Clock> = overrides.clock.unwrap_or_else(|| Arc::new(SystemClock));
    // The registry's lookups use a pool of their own (PJ8i): a request holding a main-pool
    // connection never waits on the main pool for its lookup. A test that hands in its own `Db`
    // gets a lookup pool on the same server and role.
    let (db, lookup_db) = match overrides.db {
        Some(db) => {
            // Lazy: a static composition (OpenAPI and event-catalog exports) hands in a `Db`
            // that points nowhere and must never connect (ADR-0004, ADR-0006).
            let options = db_config.with_startup_parameters((*db.pool().connect_options()).clone());
            let lookup = Db::from_pool(
                Db::pool_options(
                    db_config.lookup_max_connections,
                    db_config.lookup_acquire_timeout(),
                )
                .connect_lazy_with(options),
                db_config.statement_timeout_for(role.kind()),
            );
            (db, lookup)
        }
        None => (
            Db::connect(&db_config, role.kind()).await?,
            Db::connect_lookup(&db_config, role.kind()).await?,
        ),
    };
    // A plugin with a login of its own answers lookups through it as well.
    let lookup_db = lookup_db.with_plugin_pools_of(&db);
    let ddl = overrides.ddl.unwrap_or_else(|| {
        // The idle-in-transaction timeout is a startup parameter, as on every other pool (P5).
        Db::pool_options(2, Duration::from_secs(10))
            .connect_lazy_with(db_config.with_startup_parameters(migrator.clone()))
    });

    // The instance mode of this process (OV4f, plan D2): the gates below read it; `serve` and the
    // worker run its loop.
    let mode = wrapt_relocation::mode::ModeWatcher::new(
        db.clone(),
        clock.clone(),
        match role {
            ProcessRole::Server => wrapt_relocation::mode::ProcessKind::Server,
            ProcessRole::Worker => wrapt_relocation::mode::ProcessKind::Worker,
        },
    );

    // Registrations: the platform's, then the modules', then the caller's.
    let mut builder = AppBuilder::new();
    platform::register(&mut builder);
    services::register_all(&mut builder);
    modules::register_all(&mut builder);
    for register in overrides.extra {
        register(&mut builder);
    }
    let AppBuilder {
        modules,
        services,
        attachment_policies,
        migrations,
        clickhouse_schemas,
        graphs,
        mut sources,
        source_factories,
        provider_factories,
        membership_factories,
        events: module_events,
        others,
        mut consumers,
        queues,
        kinds,
        schedules,
        routes,
        internal_routes,
        agent_alarm,
        run_tool_gate,
        seeders,
        demo_seeders,
        extensions,
        plugin_gate,
        mcp_tools,
        collections,
        egress_directories,
        console_access,
        console_access_default,
        settings,
        ai_routes,
        privacy_entries,
        privacy_resolvers,
        platform_hooks,
        mut problems,
        review_kinds,
        shell,
        projects: projects_registration,
        ..
    } = builder;

    // Registry sources that need the pool, before anything reads `sources`.
    for factory in source_factories {
        sources.push(factory(&db));
    }

    // Search providers that need the pool; the indexer consumer takes them, so it joins the
    // consumers before `Events` is built.
    let mut provider_modules = Vec::new();
    let mut providers = Vec::new();
    for (origin, factory) in provider_factories {
        let provider = factory(&db);
        provider_modules.push((provider.module(), origin));
        providers.push(provider);
    }
    let search_providers = match wrapt_search::Providers::new(providers) {
        Ok(set) => set,
        Err(e) => {
            problems.push(format!(
                "search providers collide: {e} (registered by {})",
                provider_modules
                    .iter()
                    .map(|(module, origin)| format!("`{module}` via `{origin}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
            wrapt_search::Providers::empty()
        }
    };
    consumers.push(wrapt_search::indexer_consumer(search_providers.clone()));
    problems.extend(registration_problems(
        &modules.iter().chain(&services).collect::<Vec<_>>(),
        &graphs,
        &sources,
        &migrations,
    ));
    // Validate routes even without a key, and report them alongside other registration errors.
    let ai_registry =
        wrapt_ai::Registry::build(ai_routes, &wrapt_ai::AnthropicProvider::CAPABILITIES);
    if let Err(errors) = &ai_registry {
        problems.extend(errors.iter().cloned());
    }
    // Collisions between modules come first: they are the clearest report, and the registries
    // below would only fail on their consequences.
    let settings = match SettingsRegistry::build(settings) {
        Ok(registry) if problems.is_empty() => registry,
        Ok(_) => return Err(BuildError::Registration { problems }),
        Err(errors) => {
            problems.extend(errors);
            return Err(BuildError::Registration { problems });
        }
    };
    let settings = Settings::new(
        db.clone(),
        clock.clone(),
        settings,
        SettingsConfig::default(),
    );

    // Events, graph, identity.
    let activity_notifier = Arc::new(crate::realtime::DeferredNotifier::default());
    let consumer_gate = plugin_gate.clone();
    let mut events = Events::builder()
        .activity_notifier(activity_notifier.clone())
        // A consumer of a plugin that is not enabled is not delivered to (ADR-0115 A2).
        .consumer_gate(Arc::new(move |name| consumer_gate.consumer_runs(name)))
        // A batch runs only while the instance is not moving, and is counted until it commits
        // (the admission barrier, OV4f D2 step 5).
        .batch_gate(Arc::new({
            let mode = mode.clone();
            move |_name| {
                mode.admit()
                    .ok()
                    .map(|guard| Box::new(guard) as wrapt_events::BatchHold)
            }
        }));
    for module in module_events {
        events = events.module(module);
    }
    for (event_type, version) in others {
        events = events.event_of_others(event_type, version);
    }
    let consumer_filters: Vec<(&'static str, wrapt_events::EventFilter)> = consumers
        .iter()
        .map(|c| (c.name, c.filter.clone()))
        .collect();
    for consumer in consumers {
        events = events.consumer(consumer);
    }
    let events = events.build()?;

    let mut registry = GraphRegistry::builder();
    for graph in graphs {
        registry = registry.module(graph);
    }
    let graph = Graph::with_sink(registry.build()?, Arc::new(OutboxSink::new(events.clone())));
    // The indexers copy each entity's project from the graph (search, ADR-0112).
    search_providers.attach_graph(graph.clone());

    // The worker serves no HTTP, so it has no listener to guard.
    let listen_addrs = match role {
        ProcessRole::Server => std::iter::once(server.listen)
            .chain(server.sandbox_listen)
            .collect(),
        ProcessRole::Worker => {
            // A loopback placeholder: the worker serves no HTTP, so the selfhost loopback-http
            // exception must not depend on a listener it does not have. The server keeps its
            // real, fail-closed list.
            vec![std::net::SocketAddr::from(([127, 0, 0, 1], 0))]
        }
    };
    let identity = Identity::new(
        IdentityDeps {
            db: db.clone(),
            clock: clock.clone(),
            sink: Arc::new(AuditSink::new(events.clone())),
            // Memberships are lookups too: a principal is often loaded inside a transaction.
            membership: membership_factories
                .into_iter()
                .map(|f| f(&lookup_db))
                .collect(),
        },
        identity,
        &RuntimeEnv {
            env_name: env_name.clone(),
            listen_addrs,
            in_container: guard::running_in_container(),
        },
    )?;

    identity.set_lookup_db(lookup_db.clone());
    // A token and its consent page name what this server has.
    identity.set_absent_modules(crate::absent::modules_without(&[]));

    // The agent alarm reaches identity (token replay) and the MCP gateway (write rate limit).
    if let Some(alarm) = &agent_alarm {
        identity.set_agent_alarm(alarm.clone());
    }

    let internet_fetcher = overrides.internet_fetcher;
    let search_backend = overrides.search_backend;
    // The way back sends over the computer's connection: the move's transports are wrapped once,
    // here, so every use of them (connect, upload, commit, abort) reaches the hub (OV4g D8).
    let terminal_start = overrides
        .terminal
        .unwrap_or_else(crate::terminal::Start::system);
    let overrides_move_hooks = Arc::new(
        overrides
            .move_hooks
            .map_or_else(crate::relocation::MoveHooks::default, |hooks| {
                (*hooks).clone()
            })
            .with_reverse_transports()
            .with_link_transports(),
    );
    let pairing_join_port = overrides.pairing_join_port;
    let official_marketplace = overrides.official_marketplace;
    let host_facts = overrides
        .host_facts
        .unwrap_or_else(|| Arc::new(crate::host_facts::HostFacts::system()));
    let mail = match overrides.mail_transport {
        Some(transport) if mail.is_enabled() => {
            Mail::new(db.clone(), clock.clone(), mail, Some(transport))?
        }
        _ => Mail::from_config(db.clone(), clock.clone(), &mail)?,
    };

    // Both notifiers are installed always and report whether mail is on right now (OS6j D5): with
    // mail off a reset request answers the same and sends nothing (an admin hands the link over
    // instead), and enabling mail from the settings switches them on with no restart.
    identity.set_password_reset_notifier(Arc::new(crate::mail::ResetMailer::new(
        &mail,
        clock.clone(),
    )));
    identity.set_signup_notifier(Arc::new(crate::mail::SignupMailer::new(
        &mail,
        clock.clone(),
    )));
    identity.set_magic_link_notifier(Arc::new(crate::mail::MagicLinkMailer::new(
        &mail,
        clock.clone(),
    )));

    let injected_files = overrides.files.is_some();
    let development = env_name == crate::config::DEVELOPMENT;
    let provision = crate::config::provisions_buckets_in(&env_name);
    let files = Box::pin(files_for(
        overrides.files,
        overrides.media_toolchain,
        files_config,
        development,
        provision,
        &http,
        clock.clone(),
    ))
    .await;
    let prepare_recordings = !injected_files && files.config.provisions_buckets(provision);
    let clickhouse = match overrides.clickhouse {
        Some(handle) => Some(handle),
        None => match clickhouse_config.and_then(ClickHouseConfig::into_configured) {
            Some(config) => {
                let names: Vec<&str> = clickhouse_schemas
                    .iter()
                    .flat_map(|(_, spec)| spec.databases.iter().copied())
                    .collect();
                match ClickHouse::connect(&config) {
                    Ok(handle) => Some(handle.with_databases(Databases::identity(&names))),
                    Err(e) => {
                        problems.push(format!("[clickhouse] cannot be used: {e}"));
                        None
                    }
                }
            }
            None => None,
        },
    };
    #[cfg(feature = "bundled-plugins")]
    let analytics_archive =
        Box::pin(crate::modules::analytics::archive_reader(&files, provision)).await;
    let ai = services::ai::build(
        ai_config,
        ai_registry.map_err(|problems| BuildError::Registration { problems })?,
        db.clone(),
        settings.clone(),
        &files,
        clock.clone(),
        provision,
    )
    .await?;
    let search_backend = search_backend.or_else(|| ai.search_backend());

    // The egress directory: the composite of every registered provider (empty when none is).
    let egress: Arc<dyn EgressDirectory> = Arc::new(crate::egress::CompositeEgressDirectory::new(
        egress_directories,
    ));

    // The MCP gateway: the registry is validated here, so a bad tool fails the build, and the
    // audit writer starts. Both roles build it: the server serves `POST /mcp` from it, and every
    // process serves in-process callers (a loop run's agent) through the `ToolInvoker` over the
    // same registry (AG7 D9). Only the server mounts the router.
    let late_projects = Arc::new(crate::search::LateProjects::default());
    let (mcp_registry, audit_writer, tools) = {
        let deps = PlatformDeps {
            db: db.clone(),
            graph: graph.clone(),
            identity: identity.clone(),
        };
        let (writer, _task) = events.audit_writer(db.clone(), AuditWriterConfig::default());
        let writer = Arc::new(writer);
        // `internet.fetch` runs in the calling process, behind the `Fetcher` trait (AG3 plan
        // D13), and writes its audit rows through the same writer as the gateway. Search uses
        // the AI adapter when configured, under the same AG3 egress policy.
        let internet = InternetDeps {
            egress: egress.clone(),
            fetcher: match internet_fetcher {
                Some(fetcher) => fetcher,
                None => Arc::new(HttpFetcher::production().map_err(|reason| {
                    BuildError::Registration {
                        problems: vec![format!("the internet fetcher cannot start: {reason}")],
                    }
                })?),
            },
            recorder: Arc::new(crate::egress::FetchAudit::new(writer.clone())),
            search: search_backend,
        };
        let registry = Arc::new(crate::mcp::registry(
            &deps,
            &internet,
            late_projects.clone(),
            mcp_tools,
            &plugin_gate,
        )?);
        // A write tool is refused while the instance is moving and an admitted one is counted
        // until it ends (the admission barrier, OV4f D2 step 5).
        registry.set_write_gate(Arc::new({
            let mode = mode.clone();
            move || {
                mode.admit()
                    .map(|guard| Box::new(guard) as wrapt_mcp::WriteHold)
                    .map_err(|mode| format!("Wrapt is {mode}"))
            }
        }));
        let sink: Arc<dyn wrapt_mcp::McpAuditSink> =
            Arc::new(crate::mcp::AuditSink::new(writer.clone(), clock.clone()));
        let tools = wrapt_mcp::invoker_with_projects(
            registry.clone(),
            sink,
            Some(crate::mcp::projects_info(late_projects.clone())),
        );
        (registry, writer, tools)
    };

    // The gateway the server runs beside the managed local runner (LC1): that runner's threads
    // get its URL; `[console] gateway_url` stays the instance's gateway for every other thread.
    let mut console = console;
    console.local_gateway_url = runners
        .managed
        .console()
        .map(|(listen, _)| format!("ws://{listen}"));
    console
        .check(env_name == crate::config::DEVELOPMENT)
        .map_err(|e| BuildError::Registration {
            problems: vec![e.to_string()],
        })?;
    let terminal =
        crate::terminal::Terminal::new(&console, &files.config, &http.app_origin, terminal_start);
    let console_service = services::console::service(wrapt_console::ConsoleDeps {
        db: db.clone(),
        identity: identity.clone(),
        events: events.clone(),
        access: console_access
            .or(console_access_default)
            .unwrap_or_else(|| Arc::new(wrapt_console_api::NoConsoleAccess)),
        store: services::console::recording_store(
            &files,
            clock.clone(),
            prepare_recordings,
            terminal.is_some(),
            &http,
        )
        .await,
        config: Arc::new(console.clone()),
    })
    .map_err(|e| BuildError::Registration {
        problems: vec![e.to_string()],
    })?
    .with_managed(terminal.as_ref().map(|t| t.gateway.clone()));
    let built = services::integrations::build(
        integrations,
        &db,
        clock.clone(),
        events.clone(),
        identity.clone(),
        &public_origin,
        &plugin_gate,
    )?;
    let privacy = services::privacy::build(services::privacy::BuildInputs {
        config: &privacy_config,
        env_name: &env_name,
        db: &db,
        clock: clock.clone(),
        events: events.clone(),
        graph: graph.clone(),
        identity: identity.clone(),
        files: &files,
        http: &http,
    })?;
    // The projects registry: identity's provider (until now every principal was `Unscoped`).
    let user_recheck = wrapt_realtime::handshake::RecheckBus::new();
    let projects = services::projects::build(
        &db,
        lookup_db.clone(),
        clock.clone(),
        events.clone(),
        settings.clone(),
        &identity,
        user_recheck.clone(),
        graph.clone(),
        projects_registration,
    );
    late_projects.bind(projects.clone());
    // Every principal carries the plugins that are off (ADR-0126 section 9). A change drops the
    // cached credentials at once here; another process follows when its own gate refreshes.
    identity.set_sources_off({
        let gate = plugin_gate.clone();
        Arc::new(move || gate.sources_off())
    });
    plugin_gate.on_sources({
        let identity = identity.clone();
        Arc::new(move || identity.evict_cached_all())
    });
    let content_steps = Arc::new(services::plugins::ContentSteps::default());
    let (plugins, plugin_purges) = services::plugins::build(
        &db,
        &privacy,
        &identity,
        &built.integrations,
        &plugin_gate,
        services::plugins::SettingsPolicy::new(settings.clone(), &release.version),
        &content_steps,
        official_marketplace,
    )?;
    plugin_gate.bind(plugins.clone());
    // `plugin_data` resolves its project through the registry (ADR-0112).
    plugins.bind_project_directory(Arc::new(projects.clone()));
    services::plugins::bind_service_runtime(
        &plugins,
        &events,
        &graph,
        &identity,
        &db,
        clock.clone(),
        mode.clone(),
    );
    let local_runner_input = crate::local_runner::FactsInput {
        public_origin_loopback: crate::setup_env::is_loopback_url(&identity.config().public_origin),
        root: runners.managed.root.clone(),
        toolchain_dir: runners.managed.toolchain_dir.clone(),
        extra_path: runners.managed.extra_path.clone(),
        config_dir: loaded_from
            .config_dir
            .clone()
            .unwrap_or_else(|| wrapt_config::Loader::new().resolved_dir()),
        env_name: env_name.clone(),
        files_dir: local_files_dir,
        data_dir: loaded_from
            .vars
            .get("WRAPT_DATA_DIR")
            .map(std::path::PathBuf::from),
        vars: loaded_from.vars,
    };
    let local_runner = Arc::new(
        crate::local_runner::AppLocalRunner::new(host_facts.clone(), local_runner_input)
            .with_doctor(Arc::new(crate::local_runner::ProcessDoctor::new())),
    );
    let lima_runner = Arc::new(crate::lima_runner::AppLimaRunner::new(
        host_facts.clone(),
        crate::lima_runner::LimaFactsInput::from_config(&runners.lima),
    ));
    let delegations = Arc::new({
        let plan = MigrationPlan::declared(migrations.iter().cloned())?;
        let schemas = plan
            .plugin_schemas()
            .into_iter()
            .map(|(plugin, list)| (plugin.to_owned(), list.into_iter().cloned().collect()))
            .collect();
        crate::services::plugin_delegations::PluginDelegations::new(
            &services::plugins::first_party_catalog(),
            &schemas,
        )
    });
    let platform = Platform {
        delegations,
        db,
        mode: mode.clone(),
        collab: crate::relocation::CollabRuntimes::default(),
        keys: key_values,
        relocation: relocation_config.clone(),
        retention,
        move_hooks: overrides_move_hooks,
        move_env: Arc::new(std::sync::OnceLock::new()),
        move_runs: crate::relocation::source::Runs::default(),
        ddl,
        clock: clock.clone(),
        events,
        graph,
        identity,
        projects,
        plugins,
        plugin_gate: plugin_gate.clone(),
        plugin_purges,
        content_steps,
        settings,
        mail,
        late_jobs: wrapt_jobs::LateJobs::new(),
        demo: Arc::new(demo_seeders),
        registry_sources: sources,
        search_providers,
        zone_cache: wrapt_shell::ZoneCache::default(),
        host_facts,
        env_name,
        server,
        http,
        release,
        web,
        environment,
        files,
        clickhouse,
        ai,
        attachment_policies: Arc::new(AttachmentPolicies {
            built_in: attachment_policies,
            installed: std::sync::OnceLock::new(),
        }),
        user_recheck,
        egress,
        loops,
        analytics,
        revenue,
        #[cfg(feature = "bundled-plugins")]
        analytics_archive,
        #[cfg(feature = "bundled-plugins")]
        collector: crate::collector::StatusCell::default(),
        threads: Arc::new(ThreadsStatic {
            threads: *threads,
            runners: *runners,
            local_runner,
            lima_runner,
            pairing_runtime: std::sync::OnceLock::new(),
            join_port: pairing_join_port
                .unwrap_or(wrapt_threads::runner::pairing::DEFAULT_JOIN_PORT),
        }),
        loops_link: wrapt_threads::LoopsLink::new(),
        inbox_link: wrapt_threads::InboxLink::new(),
        threads_late: wrapt_threads::LateThreads::new(),
        #[cfg(feature = "bundled-plugins")]
        meetings_inbox: wrapt_meetings::InboxLink::new(),
        #[cfg(feature = "bundled-plugins")]
        meetings_crm: wrapt_meetings::CrmLink::new(),
        #[cfg(feature = "bundled-plugins")]
        meetings_proposals: wrapt_meetings::ProposalLink::new(),
        streams: crate::realtime::LateStreams::default(),
        tools,
        console,
        sandbox_egress_accounts: sandbox.egress_accounts.into(),
        terminal,
        console_service,
        integrations: built.integrations,
        privacy,
        github: built.github,
        google: built.google,
        digitalocean: built.digitalocean,
        #[cfg(feature = "bundled-plugins")]
        providers: built.plugins,
    };

    for hook in platform_hooks {
        hook(&platform);
    }

    // Jobs and workflows: resolve factories after their platform dependencies exist, then
    // check the shared kind namespace before building the jobs registry.
    let mut resolved = Vec::new();
    let mut workflows = Vec::new();
    for (origin, kind) in kinds {
        match kind {
            KindSource::Static(spec, handler) => resolved.push((origin, spec, handler)),
            KindSource::Factory(factory) => {
                let (spec, handler) = factory(&platform);
                resolved.push((origin, spec, handler));
            }
            KindSource::Workflow(workflow) => workflows.push((origin, workflow)),
            KindSource::WorkflowFactory(factory) => workflows.push((origin, factory(&platform))),
        }
    }
    // The privacy registry: every entry, built once the platform exists; the service gets it and
    // the identifier resolvers before any request runs.
    platform.privacy.bind_lookup_db(lookup_db.clone());
    let mut own_privacy = Vec::new();
    {
        let mut registry = wrapt_privacy_api::PrivacyRegistry::builder();
        for (_, factory) in privacy_entries {
            let entry = factory(&platform);
            for kind in &entry.maintenance_jobs {
                plugin_gate.keep_running(kind);
            }
            for rule in &entry.retention {
                if let wrapt_privacy_api::Enforcement::ModuleJob(kind) = rule.enforcement {
                    plugin_gate.keep_running(kind);
                }
            }
            own_privacy.push(entry.clone());
            registry = registry.entry(entry);
        }
        match registry.build() {
            Ok(registry) => platform.privacy.bind_registry(Arc::new(registry)),
            Err(errors) => problems.extend(errors.into_iter().map(|e| format!("privacy: {e}"))),
        }
        platform.privacy.bind_resolvers(
            privacy_resolvers
                .into_iter()
                .map(|factory| factory(&platform))
                .collect(),
        );
        // The email consent of a Google connection is a privacy consent record (ADR-0110, M5).
        platform
            .integrations
            .bind_privacy(Arc::new(platform.privacy.clone()));
    }
    let mut first: HashMap<&'static str, &str> = HashMap::new();
    for (origin, spec, _) in &resolved {
        if let Some(other) = first.insert(spec.kind, origin) {
            problems.push(format!(
                "job kind `{}` is registered by `{other}` and by `{origin}`",
                spec.kind
            ));
        }
    }
    if !workflows.is_empty() {
        // The workflow engine registers these jobs on behalf of the platform (SV9 D13).
        for kind in ["jobs.workflow_signal", "jobs.workflow_deadline"] {
            if let Some(other) = first.insert(kind, PLATFORM_ORIGIN) {
                problems.push(format!(
                    "job kind `{kind}` is registered by `{other}` and by `{PLATFORM_ORIGIN}`"
                ));
            }
        }
    }
    for (origin, workflow) in &workflows {
        let kind = workflow.kind();
        if let Some(other) = first.insert(kind, origin) {
            problems.push(format!(
                "job kind `{kind}` is registered by `{other}` and by `{origin}`"
            ));
        }
    }
    problems.extend(platform.delegations.problems());
    if !problems.is_empty() {
        return Err(BuildError::Registration { problems });
    }
    let job_gate = plugin_gate.clone();
    // Jobs and schedules of a plugin that is not enabled wait, except the retention kinds its
    // privacy entry declares and the maintenance kinds it lists (ADR-0115 A2).
    // While the instance is moving nothing is dispatched or scheduled except what finishes an
    // open erasure, which the freeze waits for before it pauses the `privacy` queue last
    // (OV4f D2 steps 2 and 5).
    let move_mode = mode.clone();
    let mut jobs = Jobs::builder(clock).kind_gate(Arc::new(move |kind| {
        job_gate.job_runs(kind)
            && match move_mode.mode() {
                wrapt_relocation_api::Mode::Normal => true,
                // A fenced target finishing a restore runs only what finishes erasures
                // (OV4f D6 step 9).
                // A moved computer reopening finishes the erasures the ledger knows in the same
                // way before it serves again (`move reopen`).
                wrapt_relocation_api::Mode::Receiving | wrapt_relocation_api::Mode::Moved => {
                    crate::relocation::runs_while_restoring(kind)
                }
                wrapt_relocation_api::Mode::Moving => crate::relocation::runs_while_moving(kind),
            }
    }));
    for queue in queues {
        jobs = jobs.queue(queue);
    }
    for (_, spec, handler) in resolved {
        jobs = jobs.job_kind(spec, handler);
    }
    for (_, workflow) in workflows {
        jobs = jobs.workflow_registration(workflow);
    }
    for schedule in schedules {
        jobs = jobs.schedule(schedule);
    }
    let jobs = jobs.build()?;
    platform.mail.bind_jobs(&jobs);
    crate::mail_settings::install(&platform);
    platform.late_jobs.bind(&jobs);
    platform.move_hooks.link.bind(&platform);
    platform.integrations.bind_jobs(&jobs);
    platform
        .integrations
        .bind_resource_router(Arc::new(platform.projects.clone()));
    platform.privacy.bind_jobs(&jobs);
    let own_modules = modules.iter().chain(&services).map(|m| m.id.clone());
    services::plugin_programs::build(
        &platform,
        &jobs,
        &migrator_url,
        own_privacy,
        own_modules.collect(),
        shell,
    );

    let plan = MigrationPlan::declared(migrations)?;
    let _ = platform
        .move_env
        .set(crate::relocation::source::MoveEnv::of(&plan, &migrator_url));
    Ok(App {
        platform: Box::new(platform),
        jobs,
        plan,
        clickhouse_schemas: clickhouse_schemas
            .into_iter()
            .map(|(_, spec)| spec)
            .collect(),
        modules,
        services,
        role,
        worker,
        relocation: relocation_config,
        routes,
        internal_routes,
        seeders,
        extensions,
        mcp_registry: (role == ProcessRole::Server).then_some(mcp_registry),
        agent_alarm,
        run_tool_gate,
        collections,
        activity_notifier,
        audit_writer: Some(audit_writer),
        review_kinds,
        consumer_filters,
        migrator: Box::new(migrator),
        migrator_url,
    })
}

/// An [`App`] composed from code alone, for the exports that print what the registrations say
/// (`wrapt-server openapi`, `wrapt-server events`): the document configuration and a lazy
/// pool that never connects, through the same [`build_with`] the server uses, so the exports
/// cannot differ from the running server.
///
/// # Errors
/// [`BuildError`] when the app cannot be composed (the errors the server would report).
pub(crate) async fn static_app() -> Result<App, BuildError> {
    use std::str::FromStr as _;
    use std::time::Duration;

    let config =
        crate::config::AppConfig::for_document().map_err(|e| BuildError::Registration {
            problems: vec![format!("the document configuration is invalid: {e}")],
        })?;
    let options = PgConnectOptions::from_str(config.migrator_url().expose()).map_err(|_| {
        wrapt_db::DbError::Config {
            reason: "the document database URL cannot be parsed",
        }
    })?;
    let pool = Db::pool_options(1, Duration::from_secs(1)).connect_lazy_with(options);
    build_with(
        config,
        ProcessRole::Server,
        Overrides {
            db: Some(Db::from_pool(pool, Duration::from_secs(1))),
            ..Overrides::default()
        },
    )
    .await
}

/// The files handle of a build: the injected store and configuration, or the one `[files]`
/// describes, with the injected media toolchain. Kept out of `build_with`, whose future is large.
async fn files_for(
    injected: Option<(Arc<dyn ObjectStore>, FilesConfig)>,
    media_toolchain: Option<Arc<dyn wrapt_files::media::MediaToolchain>>,
    configured: Option<FilesConfig>,
    development: bool,
    provision: bool,
    http: &HttpConfig,
    clock: Arc<dyn Clock>,
) -> FilesHandle {
    let mut files = match injected {
        Some((store, mut config)) => {
            if development {
                config.media.ensure_development_grant_key();
            }
            FilesHandle {
                store,
                config: Arc::new(config),
                media_toolchain: None,
                local_blob: None,
                inventory: StorageInventory::default(),
            }
        }
        None => files_handle(configured, development, provision, http, clock).await,
    };
    files.media_toolchain = media_toolchain;
    // The files service owns the attachment and the media bucket.
    files.inventory.register(&files.config.bucket());
    files.inventory.register(&files.config.media_bucket());
    files
}

/// How long the development bucket setup may take before files are given up for this run.
pub(crate) const BUCKET_SETUP_TIMEOUT: Duration = Duration::from_secs(30);

/// The files handle for `[files]` (plan D5, D9, D13): the S3 store when `[files.s3]` resolved,
/// else the unavailable one. In development with `create_buckets`, the bucket is created with
/// CORS for the app origin and the lifecycle rules; a failure logs a warning naming the endpoint
/// (never a key) and files stay unavailable until the next start. It never fails the process.
pub(crate) async fn files_handle(
    config: Option<FilesConfig>,
    development: bool,
    provision: bool,
    http: &HttpConfig,
    clock: Arc<dyn Clock>,
) -> FilesHandle {
    let mut config = config.unwrap_or_else(|| FilesConfig::new("harness"));
    if development {
        // Grants need one key per process, shared by every files instance (the origin and the
        // modules'), so it is made here, once.
        config.media.ensure_development_grant_key();
    } else if config.media.grant_key.is_none()
        && config.media.toolchain != wrapt_files::ToolchainMode::None
    {
        tracing::warn!("[files.media] grant_key is not set: playback grants are unavailable");
    }
    let config = Arc::new(config);
    let unavailable: Arc<dyn ObjectStore> = Arc::new(UnavailableStore);
    if config.backend() == Some(FilesBackend::Local) {
        return local_files(config, http, clock, unavailable).await;
    }
    let Some(s3) = &config.s3 else {
        tracing::info!("files are disabled: no [files.s3] section resolved");
        return FilesHandle {
            store: unavailable,
            config,
            media_toolchain: None,
            local_blob: None,
            inventory: StorageInventory::default(),
        };
    };
    let store: Arc<dyn ObjectStore> = Arc::new(S3Store::new(s3));
    if config.provisions_buckets(provision) {
        let setup = BucketSetup {
            cors_origin: http.app_origin.clone(),
            abort_incomplete_after_days: 7,
            staging_expire_after_days: 1,
        };
        let bucket = config.bucket();
        let outcome = tokio::time::timeout(
            BUCKET_SETUP_TIMEOUT,
            wrapt_files::ensure_buckets(store.as_ref(), &config, &setup),
        )
        .await;
        let failure = match outcome {
            Ok(Ok(())) => None,
            Ok(Err(error)) => Some(error.to_string()),
            Err(_) => Some("the bucket setup timed out".to_owned()),
        };
        if let Some(reason) = failure {
            tracing::warn!(
                endpoint = %s3.endpoint,
                %bucket,
                %reason,
                "the files store could not be set up; files are unavailable until the next start"
            );
            return FilesHandle {
                store: unavailable,
                config,
                media_toolchain: None,
                local_blob: None,
                inventory: StorageInventory::default(),
            };
        }
    }
    FilesHandle {
        store,
        config,
        media_toolchain: None,
        local_blob: None,
        inventory: StorageInventory::default(),
    }
}

/// The local-disk files handle (OS3c D5, D7): opens the store, creates the buckets with their
/// expiry rules whatever `create_buckets` says, and starts the sweeper. A failure logs a warning
/// naming the directory (never the signing key) and files stay unavailable until the next start.
async fn local_files(
    config: Arc<FilesConfig>,
    http: &HttpConfig,
    clock: Arc<dyn Clock>,
    unavailable: Arc<dyn ObjectStore>,
) -> FilesHandle {
    let off = |config: Arc<FilesConfig>| FilesHandle {
        store: unavailable.clone(),
        config,
        media_toolchain: None,
        local_blob: None,
        inventory: StorageInventory::default(),
    };
    let Some(local) = &config.local else {
        return off(config);
    };
    if config.s3.is_some() {
        tracing::warn!("[files.s3] is ignored: files.backend = \"local\" wins");
    }
    let store = match wrapt_files::LocalDiskStore::open(local, &http.app_origin) {
        Ok(store) => {
            // The listener caps upload bodies at the configured limits (ADR-0014).
            let limits = &config.limits;
            store.set_upload_caps(
                limits.single_max,
                limits.part_size.max(limits.large_part_size),
            );
            Arc::new(store)
        }
        Err(error) => {
            tracing::warn!(
                dir = %local.dir,
                %error,
                "the local files store could not be opened; files are unavailable until the next start"
            );
            return off(config);
        }
    };
    let setup = BucketSetup {
        cors_origin: http.app_origin.clone(),
        abort_incomplete_after_days: 7,
        staging_expire_after_days: 1,
    };
    let bucket = config.bucket();
    let outcome = tokio::time::timeout(
        BUCKET_SETUP_TIMEOUT,
        wrapt_files::ensure_buckets(store.as_ref(), &config, &setup),
    )
    .await;
    let failure = match outcome {
        Ok(Ok(())) => None,
        Ok(Err(error)) => Some(error.to_string()),
        Err(_) => Some("the bucket setup timed out".to_owned()),
    };
    if let Some(reason) = failure {
        tracing::warn!(
            dir = %local.dir,
            %bucket,
            %reason,
            "the local files store could not be set up; files are unavailable until the next start"
        );
        return off(config);
    }
    wrapt_files::spawn_sweeper(&store, clock);
    let listen = local.blob_listen;
    FilesHandle {
        store: store.clone(),
        config,
        media_toolchain: None,
        local_blob: Some(LocalBlob { store, listen }),
        inventory: StorageInventory::default(),
    }
}

#[cfg(test)]
mod size_guard {
    use super::App;

    /// `App` is held by value in every app test's fixture, so it sits in each async test's future.
    /// A large `App` pushes those futures over clippy's `large_futures` limit (16 KiB) and forces an
    /// allow into each test binary. Box or `Arc` whatever makes it grow, as `platform` is.
    #[test]
    fn app_stays_small() {
        let size = std::mem::size_of::<App>();
        assert!(
            size <= 1024,
            "size_of::<App>() is {size} bytes, over 1024: test futures that hold an App will trip \
             clippy::large_futures; Box or Arc the large new field"
        );
    }
}
