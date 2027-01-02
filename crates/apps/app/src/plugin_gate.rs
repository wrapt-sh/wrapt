//! The plugin runtime gate (ADR-0115 section 7, PL1b plan task 4).
//!
//! A snapshot of the `plugins.plugin` states that is cheap to read synchronously: loaded by
//! [`PluginGate::refresh`] (at start and by a periodic task, so other processes' changes arrive),
//! and updated at once by the service's change hook. Routes, MCP tools, jobs, event consumers,
//! schedules, search documents and review kinds ask it whether their owner is enabled. Anything
//! but `enabled` is gated; a plugin without a row (a composition with no database yet) passes, except an opt-in plugin (`plugin.opt_in`, not installed by default), which stays inactive until its row exists. After a failed first load ([`PluginGate::deny_until_loaded`]) every plugin is gated until a load succeeds. A refresh never overwrites a state the change hook wrote after the refresh started.
//! Names owned by no plugin (the platform and its services) are never gated. A plugin of ours that
//! is not in this build ([`crate::absent`]) is off until its package is installed: only then does
//! the service give it a state.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use wrapt_core::Clock;
use wrapt_core::time::SystemClock;
use wrapt_core::{Ctx, ErrorCode, Timestamp};
use wrapt_http::ApiError;
use wrapt_plugins::Plugins;
use wrapt_plugins_api::{PluginState, PluginsError, PluginsService};

use crate::supervise::Task;

/// The stable problem code of a gated route.
pub const UNAVAILABLE: &str = wrapt_mcp_api::PLUGIN_UNAVAILABLE;

/// Consumers that read an optional neighbour's service for every event: held, not failed, while
/// that module (a module namespace) is not enabled. `crm.tasks`, `campaigns.tasks` and `analytics.annotations_tasks` project from `TasksService`, `ab.tasks` is held with its module's other Tasks work (PL7 Tasks);
/// `crm.prices` refreshes linked deals from Revenue's price catalog; Revenue's signal feed and
/// merge repointing go through the CRM (PL7 Revenue). The others call the CRM's mail feed,
/// exports, intake or signal feed, which answer `Disabled` while the CRM is not enabled, so an
/// event would otherwise fail, retry and park (PL7 CRM). `web.company_signals` queues the job that
/// writes into the CRM (PL7 Web Analytics), and
/// `product.company_signals` applies account facts to its signal feed (PL7 Product Analytics). The CRM's
/// other consumers (`crm.timeline`, `crm.projects`) are held by their owner already.
/// `web.crm_intake` is not held since release R2 (DR5b): a form creates its person through the
/// Directory while the CRM is off, and the job itself holds a sign-up (its eligibility is a CRM
/// fact) until the CRM answers.
const CONSUMER_NEEDS: &[(&str, &str)] = &[
    ("crm.tasks", "tasks"),
    // Adopts the Directory's records: it reads the CRM's own (held with it by its name) and the
    // Directory's events.
    ("crm.directory_adopt", "directory"),
    ("crm.directory_merged", "directory"),
    ("crm.directory_unmerged", "directory"),
    ("meetings.directory_unmerged", "directory"),
    ("tasks.directory_unmerged", "directory"),
    ("campaigns.tasks", "tasks"),
    ("campaigns.touch", "crm"),
    // The person merge is the Directory's since release R2 (DR5b): the consumers read its event
    // and the graph, not the CRM.
    ("campaigns.merged", "directory"),
    ("campaigns.partner_merge", "directory"),
    ("campaigns.directory_unmerged", "directory"),
    ("analytics.annotations_tasks", "tasks"),
    ("ab.tasks", "tasks"),
    ("crm.prices", "revenue"),
    ("outreach.mail_log", "crm"),
    ("analytics.crm_sync", "crm"),
    ("meetings.crm_feed", "crm"),
    ("product.company_signals", "crm"),
    ("revenue.signals", "crm"),
    ("revenue.crm_merged", "directory"),
    ("revenue.directory_unmerged", "directory"),
    ("web.company_signals", "crm"),
    // Analytics owns the metric catalog and the signal context these two read (PL7 Analytics).
    ("web.goal_metrics", "analytics"),
    ("web.company_signals", "analytics"),
];

/// Jobs that call an optional neighbour's service: held, not failed, while that module is not
/// enabled, for the same reason as [`CONSUMER_NEEDS`]. The CRM's exports, intake and signal feed
/// answer `Disabled`, which these jobs would turn into a retry and, after the last attempt, a
/// discard; held, they keep their attempts and run after the enable (PL7 CRM review).
const JOB_NEEDS: &[(&str, &str)] = &[
    ("analytics.crm_sync", "crm"),
    // The base dimensions come from the Directory whatever the CRM's state (DR4, ADR-0126
    // section 14).
    ("analytics.directory_identifiers", "directory"),
    ("analytics.directory_sync", "directory"),
    ("web.company_signals", "crm"),
    ("product.company_signals", "crm"),
    ("web.goal_metrics", "analytics"),
    ("web.company_signals", "analytics"),
    // The copy into the Directory writes through the Directory's handle (DR3); its drift check
    // reads the CRM's rows.
    ("crm.directory_backfill", "directory"),
    ("crm.directory_adopt_reconcile", "directory"),
    ("crm.directory_merged_reconcile", "directory"),
    ("crm.directory_unmerged_reconcile", "directory"),
    ("meetings.directory_merged_reconcile", "directory"),
    ("meetings.directory_unmerged_reconcile", "directory"),
    ("revenue.directory_merged_reconcile", "directory"),
    ("revenue.directory_unmerged_reconcile", "directory"),
    ("revenue.directory_identifiers", "directory"),
    ("campaigns.directory_merged_reconcile", "directory"),
    ("campaigns.directory_unmerged_reconcile", "directory"),
    ("tasks.directory_merged_reconcile", "directory"),
    ("tasks.directory_unmerged_reconcile", "directory"),
    ("directory.drift_check", "crm"),
];

/// The module namespace of the Analytics plugin, and the graph module its entities live in.
const ANALYTICS: &str = "analytics";
const PRODUCT_GRAPH: &str = "product";

/// How often another process's change is picked up.
const REFRESH_EVERY: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Inner {
    /// Each plugin's state with the generation of the change hook that last wrote it (0 when only
    /// a refresh wrote it).
    states: RwLock<HashMap<String, (PluginState, u64)>>,
    /// Counts the changes the hook applied; a refresh that read before one must not overwrite it.
    generation: AtomicU64,
    /// Counts the changes per plugin (every `on_change`, whatever the state): an enable that
    /// is overtaken by a later change of the same plugin does nothing.
    changes: Mutex<HashMap<String, u64>>,
    /// Set while no read of the states has succeeded (a failed load at startup): every plugin is
    /// then gated, so a disabled plugin cannot run on a missing answer.
    unloaded: AtomicBool,
    /// Module namespace to plugin id.
    owners: HashMap<String, String>,
    /// The ids of our own plugins that are not in this build.
    absent: HashSet<String>,
    /// Plugins that are not installed by default (`plugin.opt_in`): without a state row they are
    /// inactive, where every other plugin without a row passes (CM6a D11).
    opt_in: HashSet<String>,
    /// Job kinds that privacy or retention declare: they keep running while disabled.
    keep: RwLock<HashSet<String>>,
    /// The service, once built (the MCP tool `plugins.list` reads through it).
    plugins: std::sync::OnceLock<Plugins>,
    /// Work a plugin needs before it counts as enabled in this process (PL5: Meetings clears its
    /// purge fence), by plugin id.
    on_enable: RwLock<HashMap<String, EnableStep>>,
    /// Set once this process has compared every contact's copied openers with the Directory
    /// ([`PluginGate::contacts_compared`]). Until then no principal names a plugin that is off,
    /// so every contact follows the CRM's rule.
    contacts_compared: AtomicBool,
    /// Run when [`PluginGate::sources_off`] answers something else.
    on_sources: RwLock<Option<SourcesHook>>,
}

/// What runs when the plugins that are off change ([`PluginGate::on_sources`]).
pub type SourcesHook = Arc<dyn Fn() + Send + Sync>;

/// An async step run when a plugin becomes enabled, before the gate opens in the process that
/// made the change. It gets the time the enable started. Must be idempotent.
pub type EnableStep = Arc<
    dyn Fn(
            Timestamp,
        )
            -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send>>
        + Send
        + Sync,
>;

/// See the [module documentation](self). Cheap to clone.
#[derive(Clone, Default)]
pub struct PluginGate {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for PluginGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginGate").finish_non_exhaustive()
    }
}

impl wrapt_plugins_api::ModuleProbe for PluginGate {
    fn enabled(&self, module_id: &str) -> bool {
        self.module_enabled(module_id)
    }

    fn installed(&self, module_id: &str) -> bool {
        self.inner
            .owners
            .get(module_id)
            .is_none_or(|plugin| !self.inner.absent.contains(plugin) || self.is_installed(plugin))
    }
}

impl PluginGate {
    /// A gate over the first-party manifests with every plugin passing until a state is read.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Inner {
                owners: crate::services::plugins::namespace_owners()
                    .into_iter()
                    .chain(crate::absent::owners())
                    .collect(),
                absent: crate::absent::owners().map(|(_, id)| id).collect(),
                opt_in: crate::services::plugins::opt_in_plugins()
                    .into_iter()
                    .collect(),
                ..Inner::default()
            }),
        }
    }

    /// A gate that maps `owners` (module namespace to plugin id) instead of the first-party
    /// manifests' (a test seam: fixture plugins that no manifest declares).
    #[doc(hidden)]
    #[must_use]
    pub fn with_owners(owners: Vec<(String, String)>) -> Self {
        Self {
            inner: Arc::new(Inner {
                owners: owners.into_iter().collect(),
                ..Inner::default()
            }),
        }
    }

    /// [`Self::guard_router`] for an axum router (a test seam).
    #[doc(hidden)]
    pub fn guard_axum(&self, router: axum::Router, origin: &str) -> axum::Router {
        self.guard_router(router, origin)
    }

    /// Hands the gate the service (once).
    pub(crate) fn bind(&self, plugins: Plugins) {
        let _ = self.inner.plugins.set(plugins);
    }

    pub(crate) fn service(&self) -> Option<&Plugins> {
        self.inner.plugins.get()
    }

    /// Records one plugin's state (the change hook's write).
    pub fn set(&self, id: &str, state: PluginState) {
        let before = self.sources_off();
        let mut states = self
            .inner
            .states
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Bumped under the lock, so an install either sees this entry or started before it.
        let generation = self.inner.generation.fetch_add(1, Ordering::SeqCst) + 1;
        states.insert(id.to_owned(), (state, generation));
        drop(states);
        self.sources_changed(before.as_ref());
    }

    /// The ids of the plugins that are not enabled, sorted: what every principal carries
    /// (`Principal::sources_off`), because what such a plugin knows about a contact opens it for
    /// nobody. `None` until [`Self::contacts_compared`].
    #[must_use]
    pub fn sources_off(&self) -> Option<Vec<String>> {
        if !self.inner.contacts_compared.load(Ordering::SeqCst) {
            return None;
        }
        let known: std::collections::BTreeSet<String> = self
            .inner
            .owners
            .values()
            .cloned()
            .chain(
                self.inner
                    .states
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .keys()
                    .cloned(),
            )
            .collect();
        Some(
            known
                .into_iter()
                .filter(|id| !self.passes(Some(id)))
                .collect(),
        )
    }

    /// Records that every contact's copied openers were compared with the Directory and
    /// repaired: from now on the contacts open through them.
    pub fn contacts_compared(&self) {
        let before = self.sources_off();
        self.inner.contacts_compared.store(true, Ordering::SeqCst);
        self.sources_changed(before.as_ref());
    }

    /// Whether [`Self::contacts_compared`] was recorded.
    #[must_use]
    pub fn contacts_are_compared(&self) -> bool {
        self.inner.contacts_compared.load(Ordering::SeqCst)
    }

    /// Registers what runs when [`Self::sources_off`] answers something else (the wiring drops
    /// the cached credentials, whose principals carry the old answer).
    pub fn on_sources(&self, hook: SourcesHook) {
        *self
            .inner
            .on_sources
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(hook);
    }

    /// Runs the hook when the plugins that are off are not `before` any more.
    fn sources_changed(&self, before: Option<&Vec<String>>) {
        if self.sources_off().as_ref() == before {
            return;
        }
        let hook = self
            .inner
            .on_sources
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(hook) = hook {
            hook();
        }
    }

    /// Gates every plugin until a read of the states succeeds ([`Self::refresh`] or
    /// [`Self::install`]). The process entry points call it before loading, so a failed load
    /// leaves plugins off, not on; names owned by no plugin still pass.
    pub fn deny_until_loaded(&self) {
        self.inner.unloaded.store(true, Ordering::SeqCst);
    }

    /// Registers the step that runs when `plugin` becomes enabled (see [`EnableStep`]).
    pub fn on_enable(&self, plugin: &str, step: EnableStep) {
        self.inner
            .on_enable
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(plugin.to_owned(), step);
    }

    /// Runs the enable step of every enabled plugin whose module is in `fenced`: the process that
    /// enabled it stopped before the step had taken the fence of an earlier purge away, and
    /// enabling an enabled plugin changes nothing. `started` is from before the states were read,
    /// so a purge that began later keeps its fence.
    pub(crate) async fn finish_enables(&self, fenced: &[String], started: Timestamp) {
        for module in fenced {
            let Some(plugin) = self.inner.owners.get(module) else {
                continue;
            };
            let step = self
                .inner
                .on_enable
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(plugin)
                .cloned();
            if let Some(step) = step.filter(|_| self.passes(Some(plugin)))
                && let Err(error) = step(started).await
            {
                tracing::warn!(%plugin, %error, "a plugin enable step failed");
            }
        }
    }

    /// Wraps the registered enable step of `plugin` (a test seam: pause the step, observe it).
    #[doc(hidden)]
    pub fn wrap_enable(&self, plugin: &str, wrap: impl FnOnce(EnableStep) -> EnableStep) {
        let mut steps = self
            .inner
            .on_enable
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(step) = steps.remove(plugin) {
            steps.insert(plugin.to_owned(), wrap(step));
        }
    }

    /// The hook the plugins service calls after a change commits. The hook is synchronous, so a
    /// plugin with an enable step (and a running runtime) opens the gate only after the step
    /// finished, on a spawned task; a failed step is logged and the gate opens anyway (the
    /// plugin's own checks then refuse, and the next enable retries).
    #[must_use]
    pub fn on_change(&self) -> wrapt_plugins::ChangeHook {
        let gate = self.clone();
        Arc::new(move |id, state| {
            let step = (state == PluginState::Enabled)
                .then(|| {
                    gate.inner
                        .on_enable
                        .read()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .get(id)
                        .cloned()
                })
                .flatten();
            // Every change takes the plugin's next sequence number at once (the hook is
            // synchronous), so an enable still running when a later change arrives can tell.
            let change = {
                let mut changes = gate
                    .inner
                    .changes
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let n = changes.entry(id.to_owned()).or_insert(0);
                *n += 1;
                *n
            };
            let started = SystemClock.now();
            let handle = tokio::runtime::Handle::try_current().ok();
            match (step, handle) {
                (Some(step), Some(handle)) => {
                    let gate = gate.clone();
                    let id = id.to_owned();
                    handle.spawn(async move {
                        if let Err(error) = step(started).await {
                            tracing::warn!(plugin = %id, %error, "a plugin enable step failed");
                        }
                        // A later change (disable, remove, purge, enable) overtook this enable:
                        // it opens nothing.
                        let current = gate
                            .inner
                            .changes
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .get(&id)
                            .copied();
                        if current == Some(change) {
                            gate.set(&id, state);
                        } else {
                            tracing::info!(plugin = %id, "a plugin enable was overtaken by a later change");
                        }
                    });
                }
                _ => gate.set(id, state),
            }
        })
    }

    /// Reads every state from the service.
    ///
    /// # Errors
    /// [`PluginsError`] when the states cannot be read; the snapshot stays as it was.
    pub async fn refresh(&self, plugins: &Plugins) -> Result<(), PluginsError> {
        let cx = Ctx::system("plugins.gate", Arc::new(SystemClock));
        let started = self.begin_refresh();
        let all = plugins.list(&cx).await?;
        self.install(started, all.into_iter().map(|p| (p.id, p.state)).collect());
        Ok(())
    }

    /// Marks the start of a read of the states; pass the result to [`Self::install`].
    #[doc(hidden)]
    #[must_use]
    pub fn begin_refresh(&self) -> u64 {
        self.inner.generation.load(Ordering::SeqCst)
    }

    /// Installs states read since `started`, except the ones the change hook wrote after
    /// `started` (the read may predate them).
    #[doc(hidden)]
    pub fn install(&self, started: u64, all: Vec<(String, PluginState)>) {
        let before = self.sources_off();
        let mut states = self
            .inner
            .states
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (id, state) in all {
            if states
                .get(&id)
                .is_some_and(|(_, written)| *written > started)
            {
                continue;
            }
            states.insert(id, (state, 0));
        }
        drop(states);
        self.inner.unloaded.store(false, Ordering::SeqCst);
        self.sources_changed(before.as_ref());
    }

    /// A kind of job that keeps running in a disabled plugin (a retention job declared by the
    /// plugin's privacy entry).
    pub fn keep_running(&self, kind: &str) {
        self.inner
            .keep
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(kind.to_owned());
    }

    fn passes(&self, plugin: Option<&String>) -> bool {
        let Some(plugin) = plugin else {
            return true;
        };
        if self.inner.unloaded.load(Ordering::SeqCst) {
            return false;
        }
        let without_state =
            || !self.inner.opt_in.contains(plugin) && !self.inner.absent.contains(plugin);
        self.inner
            .states
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(plugin)
            .map_or_else(without_state, |(s, _)| s.is_active())
    }

    /// Whether the plugin `id` has a state and was not purged.
    pub(crate) fn is_installed(&self, id: &str) -> bool {
        self.inner
            .states
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .is_some_and(|(s, _)| *s != PluginState::Purged)
    }

    /// Whether the plugin that owns module namespace `module` (a route origin, a search module)
    /// is enabled; true for a namespace no plugin owns.
    #[must_use]
    pub fn module_enabled(&self, module: &str) -> bool {
        match self.inner.owners.get(module) {
            Some(plugin) => self.passes(Some(plugin)),
            None => self
                .programs()
                .into_iter()
                .find(|(namespace, _)| namespace == module)
                .is_none_or(|(_, plugin)| self.passes(Some(&plugin))),
        }
    }

    /// The module namespace and the id of each installed plugin that is a program of its own.
    fn programs(&self) -> Vec<(String, String)> {
        let programs = self.service().and_then(Plugins::process_plugins);
        let offers = programs.map(wrapt_plugins::Programs::offers);
        offers
            .iter()
            .flat_map(|offers| offers.iter())
            .map(|offer| (offer.manifest.namespace(), offer.id.clone()))
            .collect()
    }

    /// Whether the plugin that owns `name` (`module.rest`: a tool, job kind, consumer, proposal
    /// kind) is enabled.
    #[must_use]
    pub fn name_enabled(&self, name: &str) -> bool {
        self.module_enabled(name.split('.').next().unwrap_or(name))
    }

    /// Whether event consumer `name` is delivered to: its owner is enabled and so is every
    /// plugin whose service it cannot work without ([`CONSUMER_NEEDS`]). A held consumer keeps its
    /// cursor, so its events stay unprocessed and it catches up when the plugin is enabled
    /// (ADR-0115, PL7-0).
    #[must_use]
    pub fn consumer_runs(&self, name: &str) -> bool {
        self.name_enabled(name)
            && CONSUMER_NEEDS
                .iter()
                .filter(|(consumer, _)| *consumer == name)
                .all(|(_, module)| self.module_enabled(module))
    }

    /// Whether an installed plugin that is a program of its own runs its jobs of `kind` now: it is
    /// on, or the kind also runs while it is off. `None` for a kind of nobody like that.
    fn job_of_a_program_runs(&self, kind: &str) -> Option<bool> {
        let programs = self.service().and_then(Plugins::process_plugins)?;
        programs.offers().iter().find_map(|offer| {
            let job = offer.describe.jobs.iter().find(|job| job.kind == kind)?;
            Some(offer.enabled || job.maintenance)
        })
    }

    /// Whether a job of `kind` is dispatched. A retention or maintenance kind a plugin declares
    /// keeps running while the plugin is `disabled` or in `maintenance`, not once it is `purged`
    /// (nothing is left to keep; ADR-0115 A2).
    #[must_use]
    pub fn job_runs(&self, kind: &str) -> bool {
        if let Some(runs) = self.job_of_a_program_runs(kind) {
            return runs;
        }
        (self.name_enabled(kind)
            && JOB_NEEDS
                .iter()
                .filter(|(job, _)| *job == kind)
                .all(|(_, module)| self.module_enabled(module)))
            || (self
                .inner
                .keep
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains(kind)
                && !self.purged(kind.split('.').next().unwrap_or(kind)))
    }

    /// Whether the plugin that owns module namespace `module` is `purged`.
    pub(crate) fn purged(&self, module: &str) -> bool {
        self.inner.owners.get(module).is_some_and(|plugin| {
            self.inner
                .states
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(plugin)
                .is_some_and(|(s, _)| *s == PluginState::Purged)
        })
    }

    /// The module namespaces of the plugins that are not enabled (search excludes their
    /// documents).
    #[must_use]
    pub fn disabled_modules(&self) -> Vec<String> {
        let mut hidden: Vec<String> = self
            .inner
            .owners
            .iter()
            .map(|(module, plugin)| (module.clone(), plugin.clone()))
            .chain(self.programs())
            .filter(|(_, plugin)| !self.passes(Some(plugin)))
            .map(|(module, _)| module)
            .collect();
        hidden.sort();
        hidden.dedup();
        // A contact is off with each plugin that knows it, which is a question of the contact
        // (`Self::sources_off`), not of the module. Until this process has compared the
        // contacts' openers it is the CRM's question, as before: `directory` is off with it.
        for sourced in wrapt_core::principal::SOURCED_MODULES {
            if !self.contacts_are_compared()
                && !hidden.iter().any(|m| m == sourced)
                && wrapt_core::principal::scope_sources(sourced)
                    .iter()
                    .any(|source| hidden.iter().any(|m| m == source))
            {
                hidden.push((*sourced).to_owned());
            }
        }
        // The `product` graph module also holds Analytics' metrics, annotations and event
        // definitions (PL7 Analytics): they do not resolve or search while Analytics is not
        // enabled, even when Product Analytics is.
        if !self.module_enabled(ANALYTICS) && !hidden.iter().any(|m| m == PRODUCT_GRAPH) {
            hidden.push(PRODUCT_GRAPH.to_owned());
        }
        hidden
    }

    /// Wraps `router` so every request answers 404 `plugin_unavailable` while the plugin owning
    /// `origin` is not enabled. A router of a platform origin is returned unchanged.
    pub(crate) fn guard_router<R>(&self, router: R, origin: &str) -> R
    where
        R: GuardLayer,
    {
        if !self.inner.owners.contains_key(origin) {
            return router;
        }
        router.guard(self.clone(), origin.to_owned())
    }
}

/// A router type the gate can wrap (axum's and aide's).
pub(crate) trait GuardLayer: Sized {
    fn guard(self, gate: PluginGate, origin: String) -> Self;
}

async fn guard(
    State((gate, origin)): State<(PluginGate, String)>,
    request: Request,
    next: Next,
) -> Response {
    if gate.module_enabled(&origin) {
        return next.run(request).await;
    }
    let path = request.uri().path().to_owned();
    let mut response = ApiError::from_code(ErrorCode::NotFound)
        .with_detail("This plugin is not enabled")
        .with_extension("module_code", UNAVAILABLE)
        .into_response();
    public_flags(&path, &mut response);
    response
}

/// The unauthenticated flag routes (A/B, ADR-0071) are fetched by browser SDKs from other origins:
/// the answer to `path` carries CORS `*` so the SDK sees a plain non-OK response, and is never
/// cached, so the payload returns at once after an enable. Every other answer stays as it is.
pub(crate) fn public_flags(path: &str, response: &mut Response) {
    if path.starts_with("/flags/") {
        let headers = response.headers_mut();
        headers.insert(
            axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN,
            axum::http::HeaderValue::from_static("*"),
        );
        headers.insert(
            axum::http::header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("no-store"),
        );
    }
}

impl GuardLayer for axum::Router {
    fn guard(self, gate: PluginGate, origin: String) -> Self {
        self.layer(axum::middleware::from_fn_with_state((gate, origin), guard))
    }
}

impl GuardLayer for wrapt_http::ApiRouter {
    fn guard(self, gate: PluginGate, origin: String) -> Self {
        self.layer(axum::middleware::from_fn_with_state((gate, origin), guard))
    }
}

/// The supervised task that keeps the snapshot current with other processes' changes.
pub(crate) fn refresher_task(gate: PluginGate, plugins: Plugins) -> Task {
    Task::new("plugins.gate", move |token| async move {
        loop {
            if let Err(error) = gate.refresh(&plugins).await {
                tracing::warn!(%error, "the plugin gate could not refresh");
            }
            // What the plugins that are programs offer: another process may have changed it.
            if let Some(programs) = plugins.process_plugins()
                && let Err(problem) = programs.load_offers().await
            {
                tracing::warn!(problem, "the programs of plugins could not be read");
            }
            tokio::select! {
                () = token.cancelled() => return Ok::<(), String>(()),
                () = tokio::time::sleep(REFRESH_EVERY) => {}
            }
        }
    })
}
