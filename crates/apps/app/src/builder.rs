//! [`AppBuilder`]: registration of everything a composition needs (plan D4).
//!
//! Registration has two phases because a module's handlers need the platform handles, which are
//! built from everybody's registrations:
//!
//! 1. **Static specs**, collected by `&mut AppBuilder` methods: [`module`](AppBuilder::module),
//!    [`migrations`](AppBuilder::migrations), [`graph`](AppBuilder::graph),
//!    [`registry_source`](AppBuilder::registry_source), [`events`](AppBuilder::events),
//!    [`consumer`](AppBuilder::consumer), [`queue`](AppBuilder::queue),
//!    [`job_kind`](AppBuilder::job_kind), [`workflow`](AppBuilder::workflow),
//!    [`schedule`](AppBuilder::schedule), [`mcp_tool`](AppBuilder::mcp_tool) and
//!    [`collection`](AppBuilder::collection).
//!    Runtime keys use [`setting`](AppBuilder::setting).
//! 2. **Factories** that run after the handles exist: [`job_kind_with`](AppBuilder::job_kind_with),
//!    [`workflow_with`](AppBuilder::workflow_with)
//!    and [`routes_with`](AppBuilder::routes_with) get the [`Platform`];
//!    [`registry_source_with`](AppBuilder::registry_source_with) gets the [`Db`] only and runs
//!    first, since the job factories read the registered sources;
//!    [`membership_provider_with`](AppBuilder::membership_provider_with) gets the [`Db`] only
//!    too and runs when identity is built;
//!    [`search_provider_with`](AppBuilder::search_provider_with) gets the [`Db`] only too and
//!    runs right after, since the search indexer consumer needs the providers.
//!
//! Two more registrations: [`internal_routes_with`](AppBuilder::internal_routes_with) mounts a
//! module's routes under `/api/internal` on the sandbox listener only, and
//! [`agent_alarm`](AppBuilder::agent_alarm) registers the hook identity and the MCP gateway raise
//! agent alarms on (ADR-0057 control 14), and [`run_tool_gate`](AppBuilder::run_tool_gate) the
//! hook the gateway calls for sandbox loop runs (AG6d D13).
//!
//! Registration methods never fail; a collision is recorded and reported, with the names of both
//! sides, when the build runs, so one run lists every problem.
//!
//! **No module depends on `wrapt-app`.** A module crate exports plain registration items typed
//! by platform crates (its schema, `migrator_spec()`, `module_graph()`, `module_events()`, its
//! consumers, job specs and handlers, schedules and service constructors). `wrapt-app` owns one
//! adapter per module, in `src/modules/`, that feeds those items to the builder. See
//! [`crate::modules`].

use std::collections::HashMap;
use std::sync::Arc;

use axum::Router;
use wrapt_ai_api::{PromptSet, RouteSpec};
use wrapt_clickhouse::migrate::SchemaSpec;
use wrapt_core::alarm::AgentAlarm;
use wrapt_core::principal::ProjectScope;
use wrapt_db::migrate::MigratorSpec;
use wrapt_db::{Db, Schema};
use wrapt_egress_api::EgressDirectory;
use wrapt_events::{ConsumerSpec, ModuleEvents};
use wrapt_files_api::AttachmentPolicy;
use wrapt_graph::{ModuleGraph, RegistrySource};
use wrapt_http::ApiRouter;
use wrapt_identity::MembershipProvider;
use wrapt_jobs::{JobHandler, JobSpec, QueueSpec, StaticSchedule, WorkflowRegistration};
use wrapt_mcp_api::ToolSpec;
use wrapt_realtime::CollectionSpec;
use wrapt_search_api::SearchProvider;
use wrapt_settings::SettingSpec;

use crate::Platform;
use crate::supervise::Task;

/// A registered module: its id (in the bootstrap payload's `modules`) and its schema (in the
/// grant checks).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleInfo {
    /// The module id, such as `tasks`.
    pub id: String,
    /// The schema the module owns.
    pub schema: Schema,
    /// Whether the module's rows must belong to a project (ADR-0112 "Scoping"). `PerProject`
    /// unless the adapter says otherwise with [`AppBuilder::project_scope`].
    pub project_scope: ProjectScope,
}

/// A job kind built once the platform handles exist.
pub(crate) type JobFactory = Box<dyn FnOnce(&Platform) -> (JobSpec, Arc<dyn JobHandler>)>;

/// A durable workflow built once the platform handles exist.
pub(crate) type WorkflowFactory = Box<dyn FnOnce(&Platform) -> WorkflowRegistration>;

/// The origin label of registrations made by the platform itself.
pub(crate) const PLATFORM_ORIGIN: &str = "platform";

/// A registry source built from the database pool.
pub(crate) type SourceFactory = Box<dyn FnOnce(&Db) -> Arc<dyn RegistrySource>>;

/// A membership provider built from the database pool.
pub(crate) type MembershipFactory = Box<dyn FnOnce(&Db) -> Arc<dyn MembershipProvider>>;

/// A search provider built from the database pool.
pub(crate) type ProviderFactory = Box<dyn FnOnce(&Db) -> Arc<dyn SearchProvider>>;

/// A module's HTTP routes, built from the platform handles. It can run more than once (the
/// server's router and the OpenAPI document are each built from fresh routers), so it is `Fn`.
pub(crate) type RouteFactory = Arc<dyn Fn(&Platform) -> ApiRouter + Send + Sync>;

/// What a seeder returns: a boxed future that borrows the platform handles and the context.
pub type SeedFuture<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'a>>;

/// A module's routes under `/api/internal` (sandbox listener only), built from the platform
/// handles. Called once per assembled sandbox application.
pub(crate) type InternalRouteFactory = Arc<dyn Fn(&Platform) -> axum::Router + Send + Sync>;

/// A module's development seed, run by [`seed::run`](crate::seed::run) after the users.
pub(crate) type Seeder =
    Arc<dyn for<'a> Fn(&'a Platform, &'a wrapt_core::Ctx) -> SeedFuture<'a> + Send + Sync>;

/// What a module adds to the server process beyond its REST routes (module author guide §1,
/// plan WK2a D24): an axum router merged into the public router before the standard stack, as the
/// realtime socket is, and long-running tasks supervised with the server's own.
pub struct ServerExtension {
    /// Routes merged into the public router. They get the request id, the security headers and
    /// the rate limits of the stack; a WebSocket route authenticates itself after the upgrade.
    pub router: Router,
    /// Tasks that run until the supervisor's token is cancelled.
    pub tasks: Vec<Task>,
}

impl std::fmt::Debug for ServerExtension {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerExtension")
            .field("tasks", &self.tasks.len())
            .finish_non_exhaustive()
    }
}

/// A server extension built from the platform handles. It runs once per served process.
pub(crate) type ExtensionFactory = Arc<dyn Fn(&Platform) -> ServerExtension + Send + Sync>;

/// A privacy registry entry built once the platform handles exist (`AppBuilder::privacy_with`).
/// A hook run once with the platform ([`AppBuilder::on_platform`]).
pub(crate) type PlatformHook = Box<dyn FnOnce(&Platform)>;

pub(crate) type PrivacyFactory = Box<dyn FnOnce(&Platform) -> wrapt_privacy_api::PrivacyEntry>;

/// An identifier resolver built once the platform handles exist
/// (`AppBuilder::privacy_resolver_with`).
pub(crate) type ResolverFactory =
    Box<dyn FnOnce(&Platform) -> Arc<dyn wrapt_privacy_api::SubjectResolver>>;

pub(crate) enum KindSource {
    Static(JobSpec, Arc<dyn JobHandler>),
    Factory(JobFactory),
    Workflow(WorkflowRegistration),
    WorkflowFactory(WorkflowFactory),
}

/// Collects registrations; see the [module documentation](self).
pub struct AppBuilder {
    /// The module registrations are attributed to: the last [`module`](Self::module) call.
    origin: String,
    pub(crate) modules: Vec<ModuleInfo>,
    /// Platform services (`files`, `ai`): their schemas join the grant checks, their ids are not in
    /// the bootstrap `modules`.
    pub(crate) services: Vec<ModuleInfo>,
    /// The owner modules' attachment policies, by module id.
    pub(crate) attachment_policies: HashMap<String, Arc<dyn AttachmentPolicy>>,
    pub(crate) migrations: Vec<MigratorSpec>,
    /// The ClickHouse schemas, in registration order (`migrate` runs them in this order).
    pub(crate) clickhouse_schemas: Vec<(String, SchemaSpec)>,
    pub(crate) graphs: Vec<ModuleGraph>,
    pub(crate) sources: Vec<Arc<dyn RegistrySource>>,
    pub(crate) source_factories: Vec<SourceFactory>,
    pub(crate) provider_factories: Vec<(String, ProviderFactory)>,
    pub(crate) membership_factories: Vec<MembershipFactory>,
    pub(crate) events: Vec<ModuleEvents>,
    pub(crate) others: Vec<(&'static str, u16)>,
    pub(crate) consumers: Vec<ConsumerSpec>,
    pub(crate) queues: Vec<QueueSpec>,
    pub(crate) kinds: Vec<(String, KindSource)>,
    pub(crate) schedules: Vec<StaticSchedule>,
    pub(crate) routes: Vec<(String, RouteFactory)>,
    pub(crate) internal_routes: Vec<(String, InternalRouteFactory)>,
    pub(crate) agent_alarm: Option<Arc<dyn AgentAlarm>>,
    pub(crate) run_tool_gate: Option<Arc<dyn wrapt_mcp_api::RunToolGate>>,
    pub(crate) seeders: Vec<(String, Seeder)>,
    pub(crate) demo_seeders: Vec<(String, crate::demo::DemoSeeder)>,
    pub(crate) extensions: Vec<(String, String, ExtensionFactory)>,
    /// The runtime gate registrations hook into (ADR-0115 section 7).
    pub(crate) plugin_gate: crate::plugin_gate::PluginGate,
    pub(crate) mcp_tools: Vec<ToolSpec>,
    pub(crate) collections: Vec<CollectionSpec>,
    pub(crate) egress_directories: Vec<Arc<dyn EgressDirectory>>,
    pub(crate) console_access: Option<Arc<dyn wrapt_console_api::ConsoleAccess>>,
    pub(crate) console_access_default: Option<Arc<dyn wrapt_console_api::ConsoleAccess>>,
    pub(crate) settings: Vec<(String, SettingSpec)>,
    pub(crate) ai_routes: Vec<wrapt_ai::Registration>,
    pub(crate) privacy_entries: Vec<(String, PrivacyFactory)>,
    pub(crate) privacy_resolvers: Vec<ResolverFactory>,
    pub(crate) problems: Vec<String>,
    /// Hooks that run once with the platform, after it exists (a plugin without a module adapter
    /// registers its purge handler here).
    pub(crate) platform_hooks: Vec<PlatformHook>,
    /// The proposal kinds the shell's registry holds handlers for (read-only, for the
    /// registrations report).
    pub(crate) review_kinds: Vec<&'static str>,
    /// The register of the Inbox and the review queue, to which installed plugins add.
    pub(crate) shell: Option<Arc<wrapt_shell::ShellRegistry>>,
    /// What the projects registry needs from the registrations (ADR-0112).
    pub(crate) projects: crate::services::projects::Registration,
}

impl std::fmt::Debug for AppBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppBuilder")
            .field("modules", &self.modules)
            .field("services", &self.services)
            .field("migrations", &self.migrations.len())
            .field("graphs", &self.graphs.len())
            .field("events", &self.events.len())
            .field("consumers", &self.consumers.len())
            .field("kinds", &self.kinds.len())
            .field("schedules", &self.schedules.len())
            .field("routes", &self.routes.len())
            .field("settings", &self.settings.len())
            .field("ai_routes", &self.ai_routes.len())
            .field("privacy_entries", &self.privacy_entries.len())
            .finish_non_exhaustive()
    }
}

impl AppBuilder {
    pub(crate) fn new() -> Self {
        Self {
            origin: PLATFORM_ORIGIN.to_owned(),
            modules: Vec::new(),
            services: Vec::new(),
            attachment_policies: HashMap::new(),
            migrations: Vec::new(),
            clickhouse_schemas: Vec::new(),
            graphs: Vec::new(),
            sources: Vec::new(),
            source_factories: Vec::new(),
            provider_factories: Vec::new(),
            membership_factories: Vec::new(),
            events: Vec::new(),
            others: Vec::new(),
            consumers: Vec::new(),
            queues: Vec::new(),
            kinds: Vec::new(),
            schedules: Vec::new(),
            routes: Vec::new(),
            internal_routes: Vec::new(),
            agent_alarm: None,
            run_tool_gate: None,
            seeders: Vec::new(),
            demo_seeders: Vec::new(),
            extensions: Vec::new(),
            plugin_gate: crate::plugin_gate::PluginGate::new(),
            mcp_tools: Vec::new(),
            collections: Vec::new(),
            egress_directories: Vec::new(),
            console_access: None,
            console_access_default: None,
            settings: Vec::new(),
            ai_routes: Vec::new(),
            privacy_entries: Vec::new(),
            privacy_resolvers: Vec::new(),
            problems: Vec::new(),
            platform_hooks: Vec::new(),
            review_kinds: Vec::new(),
            shell: None,
            projects: crate::services::projects::Registration::default(),
        }
    }

    pub(crate) fn set_origin(&mut self, origin: &str) {
        origin.clone_into(&mut self.origin);
    }

    /// Registers a runtime key for the current module (or the platform). The build checks
    /// its owner, name, default and uniqueness and reports all problems together.
    pub fn setting(&mut self, spec: SettingSpec) -> &mut Self {
        self.settings.push((self.origin.clone(), spec));
        self
    }

    /// Registers an AI route and its immutable prompts for the current module or service.
    /// The build validates every registration, including when AI is disabled.
    pub fn ai_route(&mut self, spec: &'static RouteSpec, prompts: PromptSet) -> &mut Self {
        self.ai_routes.push(wrapt_ai::Registration {
            origin: self.origin.clone(),
            spec,
            prompts,
        });
        self
    }

    /// Registers a module: its id goes into the bootstrap payload's `modules` and its schema into
    /// the startup grant checks. An adapter calls this first; the registrations after it, until
    /// the next `module`, are attributed to it in collision messages.
    ///
    /// A second module with the same id, or the same schema, is a build error naming both.
    pub fn module(&mut self, id: &str, schema: Schema) -> &mut Self {
        self.check_claim("module", id, &schema);
        id.clone_into(&mut self.origin);
        self.modules.push(ModuleInfo {
            id: id.to_owned(),
            schema,
            project_scope: ProjectScope::PerProject,
        });
        self
    }

    /// Declares the project scope of the module registered last (ADR-0112 "Scoping"): a module
    /// that does not call this is `PerProject`, so existing adapters need no edit. Call it
    /// right after [`module`](Self::module), as in `app.module(id, schema).project_scope(..)`.
    /// With no module registered yet it is a recorded build problem.
    pub fn project_scope(&mut self, scope: ProjectScope) -> &mut Self {
        match self.modules.last_mut() {
            Some(module) => module.project_scope = scope,
            None => self
                .problems
                .push("project_scope called before any module was registered".to_owned()),
        }
        self
    }

    /// Registers a module's report to the rollout gate (ADR-0112 "Rollout gate"):
    /// `:activateIsolation` succeeds only when every switchable module reports itself adopted with
    /// no unscoped rows. A module's package calls this when it adopts projects; until then the
    /// gate lists the module as not ready. A second report for the same module replaces the
    /// first.
    pub fn project_adoption(
        &mut self,
        adoption: Arc<dyn wrapt_projects_api::ModuleAdoption>,
    ) -> &mut Self {
        self.projects.adoptions.push(adoption);
        self
    }

    /// Registers a platform service (such as `files`): its schema joins the startup grant checks
    /// and the collision checks exactly as a module's does, but its id is **not** added to the
    /// bootstrap payload's `modules` (a service is not a product module). The registrations
    /// after it are attributed to it in collision messages.
    ///
    /// A service and a module (or two services) with the same id, or the same schema, is a build
    /// error naming both.
    pub fn service(&mut self, id: &str, schema: Schema) -> &mut Self {
        self.check_claim("service", id, &schema);
        id.clone_into(&mut self.origin);
        self.services.push(ModuleInfo {
            id: id.to_owned(),
            schema,
            project_scope: ProjectScope::PerProject,
        });
        self
    }

    /// Records a problem for every earlier module or service whose id or schema `kind` `id`
    /// takes again.
    fn check_claim(&mut self, kind: &str, id: &str, schema: &Schema) {
        let existing = self
            .modules
            .iter()
            .map(|m| ("module", m))
            .chain(self.services.iter().map(|s| ("service", s)));
        let mut problems = Vec::new();
        for (other_kind, other) in existing {
            if other.id == id {
                problems.push(format!(
                    "{kind} id `{id}` (schema `{}`) is registered twice: the first registration \
                     ({other_kind}) has schema `{}`",
                    schema.name(),
                    other.schema.name()
                ));
            } else if &other.schema == schema {
                problems.push(format!(
                    "schema `{}` is claimed by {other_kind} `{}` and by {kind} `{id}`",
                    schema.name(),
                    other.id
                ));
            }
        }
        self.problems.extend(problems);
    }

    /// Registers the module's policy for files attached to its entities (ADR-0014): the `files`
    /// service runs it after the platform's base check, and a module without one accepts no
    /// files. A second policy for one module is a build error.
    pub fn attachment_policy(
        &mut self,
        module: &str,
        policy: Arc<dyn AttachmentPolicy>,
    ) -> &mut Self {
        if self
            .attachment_policies
            .insert(module.to_owned(), policy)
            .is_some()
        {
            self.problems.push(format!(
                "an attachment policy for module `{module}` is registered twice (registered by `{}` last)",
                self.origin
            ));
        }
        self
    }

    /// Registers the ClickHouse schema (databases and migrations) a module owns. `wrapt-server
    /// migrate` runs the schemas in registration order when `[clickhouse]` is configured, and the
    /// startup check compares each with its ledger.
    ///
    /// A second schema with the same owner, or one that claims a database an earlier schema
    /// owns, is a build error naming both registrations.
    pub fn clickhouse_schema(&mut self, spec: SchemaSpec) -> &mut Self {
        let mut problems = Vec::new();
        for (origin, other) in &self.clickhouse_schemas {
            if other.owner == spec.owner {
                problems.push(format!(
                    "ClickHouse schema `{}` is registered twice (by `{origin}` and by `{}`)",
                    spec.owner, self.origin
                ));
            }
            for database in spec.databases {
                if other.databases.contains(database) {
                    problems.push(format!(
                        "ClickHouse database `{database}` is claimed by schema `{}` (registered \
                         by `{origin}`) and by schema `{}` (registered by `{}`)",
                        other.owner, spec.owner, self.origin
                    ));
                }
            }
        }
        self.problems.extend(problems);
        self.clickhouse_schemas.push((self.origin.clone(), spec));
        self
    }

    /// Registers a crate's migrator; `MigrationPlan::declared` puts it in the order of
    /// `migrators.toml`.
    pub fn migrations(&mut self, spec: MigratorSpec) -> &mut Self {
        self.migrations.push(spec);
        self
    }

    /// Registers a module's prefixes, namespaces and link kinds.
    pub fn graph(&mut self, graph: ModuleGraph) -> &mut Self {
        self.graphs.push(graph);
        self
    }

    /// Registers a module's view of its own entities, for the graph consistency job.
    pub fn registry_source(&mut self, source: Arc<dyn RegistrySource>) -> &mut Self {
        self.sources.push(source);
        self
    }

    /// Registers a module's view of its own entities, built from the database pool: a source
    /// reads the module's tables, so it needs the [`Db`]. `factory` runs once, before the job
    /// factories (the consistency job reads every registered source).
    pub fn registry_source_with(
        &mut self,
        factory: impl FnOnce(&Db) -> Arc<dyn RegistrySource> + 'static,
    ) -> &mut Self {
        self.source_factories.push(Box::new(factory));
        self
    }

    /// Registers a module's search provider (ADR-0011), built from the database pool: a provider
    /// reads the module's tables, so it needs the [`Db`]. `factory` runs once, with the registry
    /// sources, before `Events` is built (the indexer consumer needs the providers). A prefix or
    /// kind two providers claim is a build error naming both modules.
    pub fn search_provider_with(
        &mut self,
        factory: impl FnOnce(&Db) -> Arc<dyn SearchProvider> + 'static,
    ) -> &mut Self {
        self.provider_factories
            .push((self.origin.clone(), Box::new(factory)));
        self
    }

    /// Registers a module's identity membership provider (ADR-0009), built from the database
    /// pool: the sets it reports (spaces, member lists) join every principal's ids, so an
    /// entity whose ACL lists a set is visible to its members. `factory` runs once, when
    /// identity is built.
    pub fn membership_provider_with(
        &mut self,
        factory: impl FnOnce(&Db) -> Arc<dyn MembershipProvider> + 'static,
    ) -> &mut Self {
        self.membership_factories.push(Box::new(factory));
        self
    }

    /// Registers a module's event types.
    pub fn events(&mut self, events: ModuleEvents) -> &mut Self {
        self.events.push(events);
        self
    }

    /// Names an event of a plugin that a consumer of the core reads, and the version it
    /// understands: the plugin may not be in this build, and come from a package.
    pub fn reads_event(&mut self, event_type: &'static str, version: u16) -> &mut Self {
        self.others.push((event_type, version));
        self
    }

    /// Registers an event consumer.
    pub fn consumer(&mut self, consumer: ConsumerSpec) -> &mut Self {
        self.consumers.push(consumer);
        self
    }

    /// Registers a queue, or overrides the limit of one of the initial eight.
    pub fn queue(&mut self, queue: QueueSpec) -> &mut Self {
        self.queues.push(queue);
        self
    }

    /// Registers a job kind with its handler.
    pub fn job_kind(&mut self, spec: JobSpec, handler: Arc<dyn JobHandler>) -> &mut Self {
        self.kinds
            .push((self.origin.clone(), KindSource::Static(spec, handler)));
        self
    }

    /// Registers a job kind whose handler needs the platform handles (the database, the graph,
    /// the events, identity). `jobs` itself is built last from every kind, so a factory cannot
    /// take it.
    pub fn job_kind_with(
        &mut self,
        factory: impl FnOnce(&Platform) -> (JobSpec, Arc<dyn JobHandler>) + 'static,
    ) -> &mut Self {
        self.kinds
            .push((self.origin.clone(), KindSource::Factory(Box::new(factory))));
        self
    }

    /// Registers the privacy entry of the current module or service (ADR-0019, plan D13): the
    /// categories, purposes, legal bases, stores and retention rules it holds, and its C15
    /// handler. `factory` runs once, with the platform handles, after the platform exists; the
    /// composition builds the `PrivacyRegistry` from every entry (two entries for one module, a
    /// handler that reports another module, or a sweeper rule without a handler are build
    /// errors). A module's adapter calls
    /// `app.privacy_with(|p| wrapt_x::privacy_entry(Arc::new(XPrivacy::new(..p..))))`.
    pub fn privacy_with(
        &mut self,
        factory: impl FnOnce(&Platform) -> wrapt_privacy_api::PrivacyEntry + 'static,
    ) -> &mut Self {
        self.privacy_entries
            .push((self.origin.clone(), Box::new(factory)));
        self
    }

    /// Registers a hook that runs once with the platform handles, after the platform exists and
    /// before the job factories (PL6-2): a plugin with no schema, jobs or routes of its own (the
    /// ad connectors) uses it to register its purge handler.
    pub fn on_platform(&mut self, hook: impl FnOnce(&Platform) + 'static) -> &mut Self {
        self.platform_hooks.push(Box::new(hook));
        self
    }

    /// Registers an identifier resolver (ADR-0019 section 3, plan D9): it completes a subject's
    /// identifiers (user ids from emails, names from user ids, CRM person references) before the
    /// fan-out. `factory` runs once, with the platform handles.
    pub fn privacy_resolver_with(
        &mut self,
        factory: impl FnOnce(&Platform) -> Arc<dyn wrapt_privacy_api::SubjectResolver> + 'static,
    ) -> &mut Self {
        self.privacy_resolvers.push(Box::new(factory));
        self
    }

    /// Registers a durable workflow and its step job kind. A collision with any job or workflow
    /// kind is reported with both registering modules or services.
    pub fn workflow(&mut self, workflow: WorkflowRegistration) -> &mut Self {
        self.kinds
            .push((self.origin.clone(), KindSource::Workflow(workflow)));
        self
    }

    /// Registers a workflow factory that runs once with the platform handles. As with job
    /// factories, `jobs` is built last; workflows that enqueue other work may use `late_jobs`.
    pub fn workflow_with(
        &mut self,
        factory: impl FnOnce(&Platform) -> WorkflowRegistration + 'static,
    ) -> &mut Self {
        self.kinds.push((
            self.origin.clone(),
            KindSource::WorkflowFactory(Box::new(factory)),
        ));
        self
    }

    /// Registers a static schedule (reconciled into `jobs.schedule` by `Jobs::sync`).
    pub fn schedule(&mut self, schedule: StaticSchedule) -> &mut Self {
        self.schedules.push(schedule);
        self
    }

    /// Registers a module's HTTP API: `factory` gets the [`Platform`] and returns the module's
    /// [`ApiRouter`] (its paths carry their own `/api/v1` prefix, as `ApiRouter::nest` makes
    /// them). The composition merges every module's router with the platform's, so a duplicate
    /// route or `operationId` is a build error of the HTTP app. The factory runs once per
    /// assembled router and once per generated OpenAPI document, so it must be cheap and must
    /// not open connections.
    pub fn routes_with(
        &mut self,
        factory: impl Fn(&Platform) -> ApiRouter + Send + Sync + 'static,
    ) -> &mut Self {
        self.routes.push((self.origin.clone(), Arc::new(factory)));
        self
    }

    /// Registers routes of a module under `/api/internal` on the **sandbox listener only**
    /// (absent from the public listener and from the OpenAPI document). `factory` gets the
    /// [`Platform`] and returns a plain axum [`Router`](axum::Router) whose paths are relative to
    /// `/api/internal` (for example `/sandbox/{id}/events`); it should end with `with_state`. The
    /// sandbox application wraps them in the standard layers (request ids, security headers,
    /// timeout, authentication, rate limits, idempotency, problems) under `Listener::Sandbox`,
    /// next to AG3's egress routes (`http/internal_sandbox.rs`), so a handler takes
    /// `wrapt_http::Ctx` and checks who the caller is itself (the usual guard is a service
    /// account holding `sandbox:admin`). A path that another registration or the egress tier's
    /// routes already serve makes the sandbox application's assembly panic (axum's merge rule), so
    /// keep to your module's own paths.
    pub fn internal_routes_with(
        &mut self,
        factory: impl Fn(&Platform) -> axum::Router + Send + Sync + 'static,
    ) -> &mut Self {
        self.internal_routes
            .push((self.origin.clone(), Arc::new(factory)));
        self
    }

    /// Registers the hook that receives agent alarms (ADR-0057 control 14): identity raises
    /// `TokenSandboxMismatch` and the MCP gateway raises `WriteRateLimited`
    /// ([`wrapt_core::alarm`]). At most one module registers it (Threads); a second registration
    /// is a build error. Use [`wrapt_core::alarm::LateAgentAlarm`] when the implementation needs
    /// handles that exist only after the build (the jobs handle). With none, alarms are not
    /// raised.
    pub fn agent_alarm(&mut self, alarm: Arc<dyn AgentAlarm>) -> &mut Self {
        if self.agent_alarm.replace(alarm).is_some() {
            self.problems.push(format!(
                "an agent alarm is registered twice (registered by `{}` last)",
                self.origin
            ));
        }
        self
    }

    /// Registers the run-aware gate the MCP gateway calls for tool calls of sandbox loop runs
    /// (AG6d D13, ADR-0012): Loops registers it. At most one module registers it; a second
    /// registration is a build error. With none, the gateway behaves as before.
    pub fn run_tool_gate(&mut self, gate: Arc<dyn wrapt_mcp_api::RunToolGate>) -> &mut Self {
        if self.run_tool_gate.replace(gate).is_some() {
            self.problems.push(format!(
                "a run tool gate is registered twice (registered by `{}` last)",
                self.origin
            ));
        }
        self
    }

    /// Registers a server extension (plan WK2a D24): `factory` gets the [`Platform`] when a
    /// server process serves and returns the routes to merge into the public router and the
    /// tasks to supervise with the server's. A worker-only process never calls it. The `name`
    /// must be unique; a second extension with the same name is a build error.
    pub fn server_extension_with(
        &mut self,
        name: &str,
        factory: impl Fn(&Platform) -> ServerExtension + Send + Sync + 'static,
    ) -> &mut Self {
        if self.extensions.iter().any(|(n, _, _)| n == name) {
            self.problems.push(format!(
                "server extension `{name}` is registered twice (registered by `{}` last)",
                self.origin
            ));
        }
        self.extensions
            .push((name.to_owned(), self.origin.clone(), Arc::new(factory)));
        self
    }

    /// Registers an MCP tool of a module (ADR-0012). The composition adds these to the platform
    /// tools (`wrapt.whoami`, `wrapt.get`, `links.list`) and builds the registry once, so a
    /// bad or duplicate tool is a [`BuildError`](crate::BuildError).
    pub fn mcp_tool(&mut self, tool: ToolSpec) -> &mut Self {
        self.mcp_tools.push(tool);
        self
    }

    /// Registers a module's REST collection as a realtime topic, `collection:<name>` (ADR-0005):
    /// the server's realtime layer builds one `CollectionSpec` per registration. The prefix must
    /// be registered in the module's graph, or the server's build fails.
    pub fn collection(&mut self, spec: CollectionSpec) -> &mut Self {
        self.collections.push(spec);
        self
    }

    /// Registers a provider of the egress directory (AG3, ADR-0055): a module that owns sandboxes
    /// (Threads, Loops) tells the core which sandbox has which addresses, effective policy and
    /// integrations, and receives the denials. Several may be registered; the core talks to their
    /// composite ([`crate::egress::CompositeEgressDirectory`]). With none, the directory is empty
    /// and the egress tier refuses everything.
    pub fn egress_directory(&mut self, directory: Arc<dyn EgressDirectory>) -> &mut Self {
        self.egress_directories.push(directory);
        self
    }

    /// Registers the module's console access provider as the *default*: the one used unless
    /// another registers with [`console_access`](Self::console_access), which wins (tests
    /// substitute the module's provider that way). Threads registers itself here.
    pub fn default_console_access(
        &mut self,
        access: Arc<dyn wrapt_console_api::ConsoleAccess>,
    ) -> &mut Self {
        if self.console_access_default.is_some() {
            self.problems
                .push("default console access provider registered more than once".to_owned());
        } else {
            self.console_access_default = Some(access);
        }
        self
    }

    /// Registers Threads' console access seam. Until registration, every thread is unknown.
    pub fn console_access(
        &mut self,
        access: Arc<dyn wrapt_console_api::ConsoleAccess>,
    ) -> &mut Self {
        if self.console_access.is_some() {
            self.problems
                .push("console access provider registered more than once".to_owned());
        } else {
            self.console_access = Some(access);
        }
        self
    }

    /// Registers a module's development seed: `seed::run(Dataset::Sample)` calls `factory` with
    /// the platform handles and Maya's [`Ctx`](wrapt_core::Ctx) after it has created the
    /// users, in registration order. A seed must be idempotent; a failure fails the command.
    pub fn seeder(
        &mut self,
        name: &str,
        factory: impl for<'a> Fn(&'a Platform, &'a wrapt_core::Ctx) -> SeedFuture<'a>
        + Send
        + Sync
        + 'static,
    ) -> &mut Self {
        self.seeders.push((name.to_owned(), Arc::new(factory)));
        self
    }

    /// Registers a module's demo triple next to its [`seeder`](Self::seeder) (OS6f): `apply`
    /// creates the module's tagged demo records in the first project, `remove` removes the ones
    /// nobody edited, `status` counts the tags (read-only). The run order is the explicit list in
    /// [`demo::ORDER`](crate::demo::ORDER), not registration order. `name` is the module id.
    pub fn demo_seeder(
        &mut self,
        name: &str,
        apply: impl for<'a> Fn(
            &'a Platform,
            &'a wrapt_core::Ctx,
        ) -> crate::demo::DemoFuture<'a, crate::demo::DemoApplied>
        + Send
        + Sync
        + 'static,
        remove: impl for<'a> Fn(
            &'a Platform,
            &'a wrapt_core::Ctx,
        ) -> crate::demo::DemoFuture<'a, crate::demo::DemoRemoved>
        + Send
        + Sync
        + 'static,
        status: impl for<'a> Fn(&'a Platform, &'a wrapt_core::Ctx) -> crate::demo::DemoFuture<'a, u64>
        + Send
        + Sync
        + 'static,
    ) -> &mut Self {
        if self.demo_seeders.iter().any(|(n, _)| n == name) {
            self.problems
                .push(format!("demo seeder `{name}` registered more than once"));
        } else {
            self.demo_seeders.push((
                name.to_owned(),
                crate::demo::DemoSeeder::new(apply, remove, status),
            ));
        }
        self
    }
}
