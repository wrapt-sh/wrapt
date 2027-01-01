//! The plugins service: [`Plugins`] implements [`PluginsService`].
//!
//! Every transition runs in one transaction with all plugin rows locked (`SELECT ... FOR UPDATE`
//! in id order), so conflicting transitions (disable a dependent and what it requires at once)
//! serialize on database state and the requires invariant holds whichever order wins.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use wrapt_core::principal::{ModuleName, PrincipalKind, Role, ScopeLevel, register_plugin_module};
use wrapt_core::{Ctx, FieldError};
use wrapt_db::{Db, Tx};
use wrapt_plugin_sdk::content::Validated;
use wrapt_plugins_api::{
    CascadeRequest, ContentBundle, ContentSink, CoreInputs, PluginAvailability,
    PluginChangeRequest, PluginEnableRequest, PluginPref, PluginPrefsStore, PluginProgram,
    PluginPurges, PluginState, PluginView, PluginsError, PluginsService, PurgeCtx, PurgePreview,
    PurgeSafeguards, TemplateValidator,
};

use crate::SCHEMA;
use crate::audit;
use crate::catalog::PluginCatalog;
use crate::error::{db, internal, sqlx_err};
use crate::policy::PluginsPolicy;
use crate::repo::{self, PluginRow};
use crate::service_tier::panels::panel_refs;
use crate::service_tier::repo as service_repo;
use wrapt_plugin_sdk::manifest::Manifest;

/// Called with a plugin id and its new state after a change commits.
pub type ChangeHook = Arc<dyn Fn(&str, PluginState) + Send + Sync>;

/// What the service needs from the process.
pub struct PluginsDeps {
    /// The database.
    pub db: Db,
    /// What the manifests say about each plugin.
    pub catalog: PluginCatalog,
    /// The official marketplace of this build.
    pub official: wrapt_plugin_sdk::official::OfficialMarketplace,
    /// The privacy-side checks before a purge.
    pub safeguards: Arc<dyn PurgeSafeguards>,
    /// The purge handlers plugins register.
    pub purges: PluginPurges,
    /// Where the caller's plugin preferences live (the composition root implements it over
    /// identity, which owns a person's data).
    pub prefs: Arc<dyn PluginPrefsStore>,
    /// The instance settings the marketplace flow reads (`plugins.allow_local_sources`,
    /// `plugins.store_dir`, `plugins.auto_approve_unwidened_upgrades`) and the core version.
    pub policy: Arc<dyn PluginsPolicy>,
    /// Called with the plugin id and its new state after a change commits, so a runtime gate
    /// follows at once (other processes follow by their periodic refresh).
    pub on_change: Option<ChangeHook>,
    /// Identity and the vault, for service-tier plugins (PL8). Without them a service-tier
    /// install is refused `service_tier_unsupported`.
    pub service: Option<wrapt_plugins_api::ServiceTierDeps>,
    /// The semantic check of loop templates, run by the installer before it publishes content
    /// that has some; without it such content is refused `validator_unavailable` (PL6, A8).
    pub template_validator: Option<Arc<dyn TemplateValidator>>,
    /// Told after the content of a plugin changed (PL6): install, upgrade, enable, disable,
    /// remove, purge.
    pub sinks: Vec<Arc<dyn ContentSink>>,
    /// The names the core owns, so a harness piece with the same id is dropped.
    pub core: CoreInputs,
}

/// The first part of a path of the API, which no plugin may own.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct CorePath {
    /// `/api/v1/<name>`.
    pub path: String,
    /// The plugin of ours that it is kept for, when this build does not contain it.
    pub kept_for: Option<String>,
}

/// The service handle: cheap to clone.
#[derive(Clone)]
pub struct Plugins {
    pub(crate) deps: Arc<PluginsDeps>,
    /// The late-bound pieces of the service tier (events, delivery authorization).
    pub(crate) runtime: Arc<std::sync::OnceLock<crate::service_tier::runtime::ServiceRuntime>>,
    /// The review queue's proposal gate, bound once the shell exists (write tools of service
    /// plugins are held for review there, PL8 A2).
    pub(crate) proposals: Arc<std::sync::OnceLock<Arc<dyn wrapt_shell_api::ProposalService>>>,
    /// The projects registry, bound once it exists: `plugin_data` resolves its project through it
    /// (ADR-0112). Until it is bound `plugin_data` is unavailable (fails closed).
    pub(crate) projects: Arc<std::sync::OnceLock<Arc<dyn wrapt_projects_api::ProjectDirectory>>>,
    /// The Directory's purge counts for the purge preview, bound by the composition root. Until
    /// it is bound a preview of a plugin that needs it is `Unavailable` (fails closed).
    pub(crate) previews: Arc<std::sync::OnceLock<Arc<dyn wrapt_plugins_api::PurgePreviews>>>,
    /// The programs of process plugins, bound by the process that serves. Without them such a
    /// plugin cannot be installed.
    pub(crate) programs: Arc<std::sync::OnceLock<crate::process::Programs>>,
    /// The first parts of the server's own paths (`/api/v1/threads`): no plugin may own one.
    pub(crate) core_paths: Arc<std::sync::OnceLock<Vec<CorePath>>>,
    /// Parsed content by hash. The files are immutable by hash, so this is only a speed-up: state
    /// (enabled, removed, purged) is read from the database on every call.
    pub(crate) cache: Arc<Mutex<HashMap<String, Arc<Validated>>>>,
}

impl std::fmt::Debug for Plugins {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Plugins").finish_non_exhaustive()
    }
}

/// The credential gate (ADR-0009, plan amendment A3). A read takes a person who is not a guest or
/// an agent; a change takes a workspace admin, never an agent. A scoped credential (a token, a
/// service account) also needs `plugins:read` for a read and `plugins:admin` for a change; a
/// session has no scopes and passes.
pub(crate) fn gate(cx: &Ctx, write: bool) -> Result<(), PluginsError> {
    let p = cx.principal();
    if p.kind == PrincipalKind::System {
        return Ok(());
    }
    if write {
        if p.kind == PrincipalKind::Agent || p.role != Role::Admin {
            return Err(PluginsError::Forbidden);
        }
    } else if p.kind != PrincipalKind::Agent && p.role == Role::Guest {
        return Err(PluginsError::Forbidden);
    }
    if let Some(scopes) = &p.scopes {
        let level = if write {
            ScopeLevel::Admin
        } else {
            ScopeLevel::Read
        };
        let ok = register_plugin_module(wrapt_plugins_api::MODULE)
            .ok()
            .and_then(|m| m.parse::<ModuleName>().ok())
            .is_some_and(|m| scopes.grants_module(m, level));
        if !ok {
            return Err(PluginsError::Forbidden);
        }
    }
    Ok(())
}

/// The gate of the content view: a workspace admin (never an agent); a scoped credential also
/// needs `plugins:read`.
pub(crate) fn gate_admin_read(cx: &Ctx) -> Result<(), PluginsError> {
    let p = cx.principal();
    if p.kind != PrincipalKind::System && (p.kind == PrincipalKind::Agent || p.role != Role::Admin)
    {
        return Err(PluginsError::Forbidden);
    }
    gate(cx, false)
}

/// The gate of the shell's own reads and of a person's preferences (PL2): any signed-in person
/// including a guest, never an agent. A scoped credential needs `plugins:read`; a session has no
/// scopes and passes. Nothing here reaches another person's data or changes install state.
fn gate_self(cx: &Ctx) -> Result<(), PluginsError> {
    let p = cx.principal();
    if p.kind == PrincipalKind::Agent {
        return Err(PluginsError::Forbidden);
    }
    if p.kind == PrincipalKind::System {
        return Ok(());
    }
    if let Some(scopes) = &p.scopes {
        let ok = register_plugin_module(wrapt_plugins_api::MODULE)
            .ok()
            .and_then(|m| m.parse::<ModuleName>().ok())
            .is_some_and(|m| scopes.grants_module(m, ScopeLevel::Read));
        if !ok {
            return Err(PluginsError::Forbidden);
        }
    }
    Ok(())
}

/// The most a preference value may serialize to.
const PREF_VALUE_MAX: usize = 16 * 1024;

fn invalid(pointer: &str, code: &str, message: &str) -> PluginsError {
    PluginsError::Invalid(vec![FieldError::new(pointer, code, message)])
}

fn check_key(key: &str) -> Result<(), PluginsError> {
    let ok = (1..=64).contains(&key.len())
        && key.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
        });
    if ok {
        Ok(())
    } else {
        Err(invalid(
            "/key",
            "key_invalid",
            "A key is 1 to 64 characters of a-z, 0-9, underscore, dot and hyphen.",
        ))
    }
}

/// Whether the row is an HTTP service plugin (a runner is not, PL8 amendment A4).
pub(crate) fn is_http_service(row: &PluginRow) -> bool {
    row.tier == "service" && row.kind != "runner"
}

/// An installed plugin, as [`Plugins::installed`] reads it.
#[derive(Debug, Clone)]
pub struct InstalledPlugin {
    /// The plugin id.
    pub id: String,
    /// Its state.
    pub state: PluginState,
    /// The manifest of its installed version, unless it is first-party.
    pub manifest: Option<Manifest>,
}

/// One of the changes of state.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Enable,
    Disable,
    Remove,
}

/// What a change carries besides the action (`cascade`, `with_requirements`, `restore`).
#[derive(Default)]
struct Options<'a> {
    cascade: Option<&'a CascadeRequest>,
    with_requirements: Option<&'a [String]>,
    restore: Option<&'a [String]>,
}

impl Action {
    const fn name(self) -> &'static str {
        match self {
            Self::Enable => "enable",
            Self::Disable => "disable",
            Self::Remove => "remove",
        }
    }
}

/// The id of the Directory plugin: a plugin that requires it has a purge preview.
const DIRECTORY_PLUGIN: &str = "directory";

impl Plugins {
    /// A service over `deps`.
    #[must_use]
    pub fn new(deps: PluginsDeps) -> Self {
        Self {
            deps: Arc::new(deps),
            runtime: Arc::new(std::sync::OnceLock::new()),
            proposals: Arc::new(std::sync::OnceLock::new()),
            projects: Arc::new(std::sync::OnceLock::new()),
            previews: Arc::new(std::sync::OnceLock::new()),
            programs: Arc::new(std::sync::OnceLock::new()),
            core_paths: Arc::new(std::sync::OnceLock::new()),
            cache: Arc::default(),
        }
    }

    /// Deletes the stored files of a content plugin: every `by-hash` directory its versions
    /// recorded, except one that a version of another plugin that is not purged also records.
    async fn purge_content(&self, tx: &mut Tx, id: &str) -> Result<(), PluginsError> {
        let hashes = repo::hashes_of(tx, id).await.map_err(sqlx_err)?;
        let base = self.deps.policy.store_dir().join("by-hash");
        for hash in hashes {
            // A recorded hash is hex by construction; refuse anything else before it reaches a path.
            if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                continue;
            }
            if repo::hash_used_by_others(tx, id, &hash)
                .await
                .map_err(sqlx_err)?
            {
                continue;
            }
            let dir = base.join(&hash);
            let removed = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(dir))
                .await
                .map_err(|e| internal(&e))?;
            match removed {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    tracing::error!(plugin = id, error = %e, "removing a plugin's stored files failed");
                    return Err(PluginsError::PurgeFailed);
                }
            }
        }
        Ok(())
    }

    /// Tells the server that a plugin's row has another state. When this ends, requests see it.
    pub(crate) async fn changed(&self, row: &PluginRow) {
        if let (Some(hook), Some(state)) = (&self.deps.on_change, PluginState::parse(&row.state)) {
            hook(&row.id, state);
        }
        if row.tier == "process"
            && let Some(programs) = self.programs.get()
        {
            programs.changed(&row.id).await;
        }
    }

    /// Fails with `NotFound` unless a plugin with this id is installed (any state).
    async fn require_plugin(&self, cx: &Ctx, id: &str) -> Result<(), PluginsError> {
        let mut tx = self.begin(cx).await?;
        let rows = self.rows(&mut tx, false).await.map_err(sqlx_err)?;
        tx.rollback().await.map_err(|e| db(&e))?;
        if rows.iter().any(|r| r.id == id) {
            Ok(())
        } else {
            Err(PluginsError::NotFound)
        }
    }

    /// Binds the projects registry (the first binding wins); returns whether this call bound it.
    pub fn bind_project_directory(
        &self,
        directory: Arc<dyn wrapt_projects_api::ProjectDirectory>,
    ) -> bool {
        self.projects.set(directory).is_ok()
    }

    /// Binds the Directory's purge counts (the first binding wins); returns whether this call
    /// bound it.
    pub fn bind_purge_previews(&self, previews: Arc<dyn wrapt_plugins_api::PurgePreviews>) -> bool {
        self.previews.set(previews).is_ok()
    }

    /// The settings this service reads.
    #[must_use]
    pub fn policy(&self) -> Arc<dyn PluginsPolicy> {
        self.deps.policy.clone()
    }

    /// The programs of process plugins, once they are bound.
    #[must_use]
    pub fn process_plugins(&self) -> Option<&crate::process::Programs> {
        self.programs.get()
    }

    /// Binds the programs of process plugins (the first binding wins); returns whether this call
    /// bound them.
    pub fn bind_programs(&self, programs: crate::process::Programs) -> bool {
        if let Some(hook) = &self.deps.on_change {
            programs.on_change(hook.clone());
        }
        self.programs.set(programs).is_ok()
    }

    /// Tells the service which paths the server answers itself.
    pub fn bind_core_paths(&self, paths: Vec<CorePath>) -> bool {
        self.core_paths.set(paths).is_ok()
    }

    pub(crate) async fn begin(&self, cx: &Ctx) -> Result<Tx, PluginsError> {
        Tx::begin(&self.deps.db, SCHEMA, cx)
            .await
            .map_err(|e| db(&e))
    }

    /// Every installed plugin, by id (`lock`: `FOR UPDATE`): the rows of the registry without the
    /// first-party plugins that this build does not contain.
    pub(crate) async fn rows(
        &self,
        tx: &mut Tx,
        lock: bool,
    ) -> Result<Vec<PluginRow>, sqlx::Error> {
        let mut rows = repo::all(tx, lock).await?;
        rows.retain(|r| {
            r.marketplace_id != crate::install::FIRST_PARTY || !self.deps.catalog.is_absent(&r.id)
        });
        Ok(rows)
    }

    /// The catalog with the stored manifests of installed marketplace plugins (D14), read in the
    /// caller's transaction so the lifecycle checks and the rows agree.
    pub(crate) async fn catalog(&self, tx: &mut Tx) -> Result<PluginCatalog, PluginsError> {
        let installed = repo::installed_manifests(tx).await.map_err(sqlx_err)?;
        Ok(self.deps.catalog.with_installed(&installed))
    }

    /// Holds every plugin as it is until `tx`, a transaction of any module, ends: installs,
    /// upgrades, state changes and purges wait for it, and it waits for one that is under way.
    /// What [`installed`](Self::installed) reads afterwards stays true for the transaction. Take it
    /// before `tx` locks a row: a purge holds the plugins while its handlers lock rows of modules.
    ///
    /// # Errors
    /// A database failure, and a wait longer than the transaction's statement timeout.
    pub async fn hold(&self, tx: &mut Tx) -> Result<(), PluginsError> {
        repo::hold_installs(tx).await.map_err(sqlx_err)
    }

    /// As [`hold`](Self::hold), and answers `false` at once while an install, a state change or a
    /// purge is under way.
    ///
    /// # Errors
    /// A database failure.
    pub async fn try_hold(&self, tx: &mut Tx) -> Result<bool, PluginsError> {
        repo::try_hold_installs(tx).await.map_err(sqlx_err)
    }

    /// Every installed plugin with its state, and the stored manifest of a plugin that is not
    /// first-party (the composition root embeds the others). One read, for what a request asks of
    /// all plugins at once.
    ///
    /// # Errors
    /// A database failure.
    pub async fn installed(&self, cx: &Ctx) -> Result<Vec<InstalledPlugin>, PluginsError> {
        let mut tx = self.begin(cx).await?;
        let rows = self.rows(&mut tx, false).await.map_err(sqlx_err)?;
        let mut manifests: std::collections::HashMap<String, serde_json::Value> =
            repo::installed_manifests(&mut tx)
                .await
                .map_err(sqlx_err)?
                .into_iter()
                .collect();
        tx.rollback().await.map_err(|e| db(&e))?;
        Ok(rows
            .into_iter()
            .map(|r| InstalledPlugin {
                state: PluginState::parse(&r.state).unwrap_or(PluginState::Disabled),
                manifest: manifests
                    .remove(&r.id)
                    .and_then(|v| serde_json::from_value(v).ok()),
                id: r.id,
            })
            .collect())
    }

    fn program_view(&self, row: &crate::process::repo::ProgramRow, admin: bool) -> PluginProgram {
        let (state, version) = self.programs.get().map_or(("stopped", None), |programs| {
            programs.status(&row.plugin_id)
        });
        let state = if row.step() == crate::process::repo::Step::Purging {
            crate::process::PURGING
        } else {
            state
        };
        PluginProgram {
            state: state.to_owned(),
            version,
            changing_to: row.next_version.clone(),
            problem: row.problem.clone().filter(|_| admin),
        }
    }

    /// Adds what is known about the plugin's program, and what its marketplace has for it, to the
    /// answer of a change that is done. That it cannot be read does not make the change fail.
    pub(crate) async fn complete(&self, cx: &Ctx, plugin: &mut PluginView) {
        // What is linked into the build has neither.
        if plugin.marketplace == crate::install::FIRST_PARTY {
            return;
        }
        match self.get(cx, &plugin.id).await {
            Ok(now) => {
                plugin.program = now.program;
                plugin.update = now.update;
                plugin.withdrawn = now.withdrawn;
            }
            Err(e) => tracing::warn!(plugin = plugin.id, error = %e, "the plugin is not complete"),
        }
    }

    pub(crate) fn view(catalog: &PluginCatalog, row: &PluginRow) -> PluginView {
        let entry = catalog.entry(&row.id);
        PluginView {
            id: row.id.clone(),
            name: entry.name,
            version: row.installed_version.clone(),
            tier: row.tier.clone(),
            kind: row.kind.clone(),
            state: PluginState::parse(&row.state).unwrap_or(PluginState::Disabled),
            removable: entry.removable,
            core: entry.core,
            requires: entry.requires.into_iter().collect(),
            foundation: entry.foundation,
            optional: entry.optional.into_iter().collect(),
            cascade_from: row.cascade_from.clone(),
            marketplace: row.marketplace_id.clone(),
            updated_at: row.updated_at,
            credentials: None,
            program: None,
            update: None,
            withdrawn: false,
        }
    }

    /// The plugins in `ids` that are not enabled in `rows`.
    fn not_enabled(rows: &[PluginRow], ids: impl IntoIterator<Item = String>) -> Vec<String> {
        ids.into_iter()
            .filter(|id| {
                !rows
                    .iter()
                    .any(|r| r.id == *id && r.state == PluginState::Enabled.as_str())
            })
            .collect()
    }

    /// The enabled plugins among `ids`.
    fn enabled(rows: &[PluginRow], ids: impl IntoIterator<Item = String>) -> Vec<String> {
        ids.into_iter()
            .filter(|id| {
                rows.iter()
                    .any(|r| r.id == *id && r.state == PluginState::Enabled.as_str())
            })
            .collect()
    }

    async fn transition(
        &self,
        cx: &Ctx,
        id: &str,
        action: Action,
        options: &Options<'_>,
    ) -> Result<PluginView, PluginsError> {
        gate(cx, true)?;
        let mut tx = self.begin(cx).await?;
        // Lock order everywhere: the install advisory lock first, then the plugin rows. Rows and
        // catalog are read after the lock, so a concurrent install that committed first is seen
        // (READ COMMITTED takes a new snapshot per statement).
        repo::lock_installs(&mut tx).await.map_err(sqlx_err)?;
        let rows = self.rows(&mut tx, true).await.map_err(sqlx_err)?;
        let row = rows
            .iter()
            .find(|r| r.id == id)
            .ok_or(PluginsError::NotFound)?
            .clone();
        let catalog = self.catalog(&mut tx).await?;
        let entry = catalog.entry(id);
        if entry.core {
            return Err(PluginsError::CoreImmutable);
        }
        if action == Action::Remove && !entry.removable {
            return Err(PluginsError::NotRemovable);
        }
        // Only a foundation takes a cascade or a restore.
        let wants_cascade =
            options.cascade.is_some() || options.restore.is_some_and(|ids| !ids.is_empty());
        if wants_cascade && !entry.foundation {
            return Err(PluginsError::CascadeUnsupported);
        }
        if row.tier == "process"
            && crate::process::repo::one(&mut tx, id)
                .await
                .map_err(sqlx_err)?
                .is_some_and(|p| p.step() == crate::process::repo::Step::Purging)
        {
            return Err(PluginsError::InvalidState("being purged"));
        }
        let from = PluginState::parse(&row.state).ok_or_else(|| internal(&"unknown state"))?;
        let to = match (action, from) {
            (_, PluginState::Purged) => return Err(PluginsError::InvalidState("purged")),
            (Action::Enable, PluginState::Enabled)
                if options.restore.is_none_or(<[String]>::is_empty) =>
            {
                // Already there: nothing changes, nothing is audited.
                tx.rollback().await.map_err(|e| db(&e))?;
                let mut view = Self::view(&catalog, &row);
                self.complete(cx, &mut view).await;
                return Ok(view);
            }
            (Action::Disable, PluginState::Disabled)
            | (Action::Remove, PluginState::Maintenance) => {
                tx.rollback().await.map_err(|e| db(&e))?;
                let mut view = Self::view(&catalog, &row);
                self.complete(cx, &mut view).await;
                return Ok(view);
            }
            (Action::Disable, PluginState::Maintenance) => {
                return Err(PluginsError::InvalidState("maintenance"));
            }
            (Action::Enable, _) => PluginState::Enabled,
            (Action::Disable, _) => PluginState::Disabled,
            (Action::Remove, _) => PluginState::Maintenance,
        };
        // The plugins this change moves, in the order they move, with the state each leaves.
        let mut moved: Vec<PluginRow> = Vec::new();
        let mut minted: Vec<(wrapt_plugins_api::ServiceCredentials, uuid::Uuid)> = Vec::new();
        let mut target_credentials = None;
        let mut target = row.clone();
        // Identity commits on its own, so any error after a mint leaves the block and revokes
        // every account minted so far before it returns.
        let walked = async {
            match action {
                Action::Enable => {
                    let mut states: HashMap<String, String> = rows
                        .iter()
                        .map(|r| (r.id.clone(), r.state.clone()))
                        .collect();
                    let missing: BTreeSet<String> =
                        Self::not_enabled(&rows, catalog.requires_closure(id))
                            .into_iter()
                            .collect();
                    match options.with_requirements {
                        Some(named) => {
                            let named: BTreeSet<String> = named.iter().cloned().collect();
                            if named != missing {
                                return Err(PluginsError::RequirementsChanged(
                                    missing.into_iter().collect(),
                                ));
                            }
                            if missing
                                .iter()
                                .any(|m| states.get(m).is_some_and(|s| s == "purged"))
                            {
                                return Err(PluginsError::InvalidState("purged"));
                            }
                        }
                        None if !missing.is_empty() => {
                            return Err(PluginsError::RequiresDisabled(
                                missing.into_iter().collect(),
                            ));
                        }
                        None => {}
                    }
                    let mut sequence = catalog.in_requires_order(&missing);
                    if from != PluginState::Enabled {
                        sequence.push(id.to_owned());
                    }
                    if let Some(restore) = options.restore {
                        let mut wanted = BTreeSet::new();
                        for r in restore {
                            let restored = rows.iter().find(|x| x.id == *r);
                            let ok = match restored {
                                Some(x) if x.state == "purged" => {
                                    return Err(PluginsError::InvalidState("purged"));
                                }
                                Some(x) => x.cascade_from.as_deref() == Some(id),
                                None => false,
                            };
                            if !ok {
                                return Err(invalid(
                                    "/restore",
                                    "not_restorable",
                                    "Only plugins that were switched off with this one can be switched back on with it.",
                                ));
                            }
                            wanted.insert(r.clone());
                        }
                        sequence.extend(catalog.in_requires_order(&wanted));
                    }
                    for pid in sequence {
                        let current = rows
                            .iter()
                            .find(|r| r.id == pid)
                            .ok_or(PluginsError::NotFound)?
                            .clone();
                        let wanted_requires = catalog.requires_closure(&pid);
                        let off: Vec<String> = wanted_requires
                            .into_iter()
                            .filter(|r| states.get(r).is_none_or(|s| s != "enabled"))
                            .collect();
                        if !off.is_empty() {
                            return Err(PluginsError::RequiresDisabled(off));
                        }
                        let was = PluginState::parse(&current.state)
                            .ok_or_else(|| internal(&"unknown state"))?;
                        if was == PluginState::Enabled {
                            continue;
                        }
                        let updated = repo::set_state(&mut tx, &pid, PluginState::Enabled.as_str())
                            .await
                            .map_err(sqlx_err)?;
                        audit::record(
                            &mut tx,
                            cx,
                            action.name(),
                            &pid,
                            was.as_str(),
                            PluginState::Enabled.as_str(),
                        )
                        .await?;
                        // A service plugin's token follows its state (PL8 D8): enable mints a new
                        // one, shown once in this answer for the plugin the admin asked about; one
                        // enabled along the way gets a new token to rotate when it is needed.
                        if is_http_service(&current) {
                            let m = self.mint_for_installed(cx, &mut tx, &current).await?;
                            if pid == id {
                                target_credentials = Some(m.0.clone());
                            }
                            minted.push(m);
                        }
                        states.insert(pid.clone(), PluginState::Enabled.as_str().to_owned());
                        if pid == id {
                            target = updated.clone();
                        }
                        moved.push(updated);
                    }
                }
                Action::Disable | Action::Remove => {
                    let dependents = if entry.foundation {
                        catalog.dependents_closure(id)
                    } else {
                        catalog.dependents(id)
                    };
                    let users = Self::enabled(&rows, dependents);
                    let mut cascaded: Vec<String> = Vec::new();
                    if let Some(cascade) = options.cascade {
                        let named: BTreeSet<&String> = cascade.expected.iter().collect();
                        let current: BTreeSet<&String> = users.iter().collect();
                        if named != current {
                            return Err(PluginsError::DependentsChanged(users));
                        }
                        // Dependents first, the ones that require others last, then the foundation.
                        let mut order =
                            catalog.in_requires_order(&users.iter().cloned().collect::<BTreeSet<_>>());
                        order.reverse();
                        cascaded = order;
                    } else if !users.is_empty() {
                        return Err(PluginsError::RequiredBy(users));
                    }
                    for pid in &cascaded {
                        let current = rows
                            .iter()
                            .find(|r| r.id == *pid)
                            .ok_or(PluginsError::NotFound)?
                            .clone();
                        let updated = repo::set_state_from(
                            &mut tx,
                            pid,
                            PluginState::Disabled.as_str(),
                            Some(id),
                        )
                        .await
                        .map_err(sqlx_err)?;
                        audit::record_cascade(
                            &mut tx,
                            cx,
                            "disable",
                            pid,
                            PluginState::Enabled.as_str(),
                            PluginState::Disabled.as_str(),
                            id,
                        )
                        .await?;
                        if is_http_service(&current) {
                            self.revoke_credentials(cx, &mut tx, pid).await?;
                        }
                        moved.push(updated);
                    }
                    let updated = repo::set_state(&mut tx, id, to.as_str())
                        .await
                        .map_err(sqlx_err)?;
                    if options.cascade.is_some() {
                        audit::record_cascade(
                            &mut tx,
                            cx,
                            action.name(),
                            id,
                            from.as_str(),
                            to.as_str(),
                            id,
                        )
                        .await?;
                    } else {
                        audit::record(&mut tx, cx, action.name(), id, from.as_str(), to.as_str())
                            .await?;
                    }
                    if is_http_service(&row) {
                        self.revoke_credentials(cx, &mut tx, id).await?;
                    }
                    target = updated.clone();
                    moved.push(updated);
                }
            }
            Ok::<(), PluginsError>(())
        }
        .await;
        if let Err(e) = walked {
            for (_, account) in &minted {
                self.unmint(cx, *account).await;
            }
            return Err(e);
        }
        if let Err(e) = tx.commit().await {
            for (_, account) in &minted {
                self.unmint(cx, *account).await;
            }
            return Err(db(&e));
        }
        for changed in &moved {
            self.changed(changed).await;
        }
        if action == Action::Remove
            && target.tier == "process"
            && let Some(programs) = self.programs.get()
        {
            programs.removed(id);
        }
        if action == Action::Enable {
            for changed in moved.iter().filter(|r| is_http_service(r)) {
                self.health_after_commit(cx, &changed.id).await;
            }
        }
        let mut view = Self::view(&catalog, &target);
        view.credentials = target_credentials;
        for changed in moved.iter().filter(|r| r.tier == "content") {
            self.notify_content(cx, &changed.id).await;
        }
        self.complete(cx, &mut view).await;
        Ok(view)
    }

    /// Mints a token for the installed version of a service plugin: its approved permissions come
    /// from the stored manifest, its projects from its last credential.
    async fn mint_for_installed(
        &self,
        cx: &Ctx,
        tx: &mut Tx,
        row: &PluginRow,
    ) -> Result<(wrapt_plugins_api::ServiceCredentials, uuid::Uuid), PluginsError> {
        let manifest = repo::version_manifest(tx, &row.id, &row.installed_version)
            .await
            .map_err(sqlx_err)?
            .and_then(|v| serde_json::from_value::<wrapt_plugin_sdk::manifest::Manifest>(v).ok())
            .ok_or_else(|| internal(&"the installed manifest is missing"))?;
        let projects = service_repo::last_credential(tx, &row.id)
            .await
            .map_err(sqlx_err)?
            .map(|c| c.project_ids)
            .unwrap_or_default();
        self.mint_credentials(cx, tx, &row.id, &manifest.permissions, &projects)
            .await
    }
}

#[async_trait]
impl PluginsService for Plugins {
    async fn list(&self, cx: &Ctx) -> Result<Vec<PluginView>, PluginsError> {
        gate(cx, false)?;
        let mut tx = self.begin(cx).await?;
        let rows = self.rows(&mut tx, false).await.map_err(sqlx_err)?;
        let catalog = self.catalog(&mut tx).await?;
        let programs = crate::process::repo::all(&mut tx).await.map_err(sqlx_err)?;
        let markets = repo::markets(&mut tx).await.map_err(sqlx_err)?;
        tx.rollback().await.map_err(|e| db(&e))?;
        // The reason of a failure can quote the program's log.
        let admin = gate_admin_read(cx).is_ok();
        let mut views: Vec<PluginView> = rows
            .iter()
            .map(|r| {
                let mut view = Self::view(&catalog, r);
                view.program = programs
                    .iter()
                    .find(|p| p.plugin_id == r.id && r.state != PluginState::Purged.as_str())
                    .map(|p| Box::new(self.program_view(p, admin)));
                view
            })
            .collect();
        self.add_news(&mut views, &markets);
        Ok(views)
    }

    async fn get(&self, cx: &Ctx, id: &str) -> Result<PluginView, PluginsError> {
        self.list(cx)
            .await?
            .into_iter()
            .find(|p| p.id == id)
            .ok_or(PluginsError::NotFound)
    }

    async fn enable(&self, cx: &Ctx, id: &str) -> Result<PluginView, PluginsError> {
        self.transition(cx, id, Action::Enable, &Options::default())
            .await
    }

    async fn disable(&self, cx: &Ctx, id: &str) -> Result<PluginView, PluginsError> {
        self.transition(cx, id, Action::Disable, &Options::default())
            .await
    }

    async fn remove(&self, cx: &Ctx, id: &str) -> Result<PluginView, PluginsError> {
        self.transition(cx, id, Action::Remove, &Options::default())
            .await
    }

    async fn enable_with(
        &self,
        cx: &Ctx,
        id: &str,
        request: &PluginEnableRequest,
    ) -> Result<PluginView, PluginsError> {
        let options = Options {
            cascade: None,
            with_requirements: request.with_requirements.as_deref(),
            restore: request.restore.as_deref(),
        };
        self.transition(cx, id, Action::Enable, &options).await
    }

    async fn disable_with(
        &self,
        cx: &Ctx,
        id: &str,
        request: &PluginChangeRequest,
    ) -> Result<PluginView, PluginsError> {
        let options = Options {
            cascade: request.cascade.as_ref(),
            ..Options::default()
        };
        self.transition(cx, id, Action::Disable, &options).await
    }

    async fn remove_with(
        &self,
        cx: &Ctx,
        id: &str,
        request: &PluginChangeRequest,
    ) -> Result<PluginView, PluginsError> {
        let options = Options {
            cascade: request.cascade.as_ref(),
            ..Options::default()
        };
        self.transition(cx, id, Action::Remove, &options).await
    }

    async fn purge(&self, cx: &Ctx, id: &str, confirm: &str) -> Result<PluginView, PluginsError> {
        gate(cx, true)?;
        let mut tx = self.begin(cx).await?;
        repo::lock_installs(&mut tx).await.map_err(sqlx_err)?;
        let rows = self.rows(&mut tx, true).await.map_err(sqlx_err)?;
        let row = rows
            .iter()
            .find(|r| r.id == id)
            .ok_or(PluginsError::NotFound)?;
        let catalog = self.catalog(&mut tx).await?;
        let tier = row.tier.clone();
        let http_service = is_http_service(row);
        if catalog.entry(id).core {
            return Err(PluginsError::CoreImmutable);
        }
        if row.state != PluginState::Maintenance.as_str() {
            return Err(PluginsError::NotInMaintenance);
        }
        if confirm != id {
            return Err(PluginsError::Invalid(vec![FieldError::new(
                "/confirm",
                "confirm_mismatch",
                "Type the plugin id to confirm the purge.",
            )]));
        }
        // A foundation's data may be referenced by its dependents' rows, so they go first.
        if catalog.is_foundation(id) {
            let holding: Vec<String> = catalog
                .dependents_closure(id)
                .into_iter()
                .filter(|d| {
                    rows.iter()
                        .any(|r| r.id == *d && r.state != PluginState::Purged.as_str())
                })
                .collect();
            if !holding.is_empty() {
                return Err(PluginsError::DependentsNotPurged(holding));
            }
        }
        // Privacy and retention keep the data until nothing needs it (A1); the plugin stays in
        // `maintenance` with its handlers running.
        let blockers = self.deps.safeguards.blockers(cx, id).await?;
        if !blockers.is_empty() {
            return Err(PluginsError::PurgeBlocked(blockers));
        }
        if tier == "process" {
            tx.rollback().await.map_err(|e| db(&e))?;
            let plugins = self.clone();
            let (cx, id) = (cx.clone(), id.to_owned());
            plugins.purge_program(&cx, &id).await?;
            return plugins.get(&cx, &id).await;
        }
        let run = async |handler: &dyn wrapt_plugins_api::PluginPurge| {
            handler
                .purge(PurgeCtx { plugin: id, cx })
                .await
                .map_err(|e| {
                    tracing::error!(plugin = id, error = %e, "plugin purge handler failed");
                    PluginsError::PurgeFailed
                })
        };
        if let Some(handler) = self.deps.purges.get(id) {
            run(handler.as_ref()).await?;
        } else if tier == "content" {
            // A content plugin has no tables: its data is the stored files (D14).
            self.purge_content(&mut tx, id).await?;
        } else if http_service {
            // A service plugin: its token (already revoked by the remove), documents, deliveries,
            // credential links and health, then its stored files (PL8 D8). What other plugins
            // hold for it (its fields on people and organizations) goes first.
            for handler in self.deps.purges.for_service_plugins() {
                run(handler.as_ref()).await?;
            }
            self.revoke_credentials(cx, &mut tx, id).await?;
            service_repo::purge_plugin_rows(&mut tx, id)
                .await
                .map_err(sqlx_err)?;
            self.purge_content(&mut tx, id).await?;
        } else {
            return Err(PluginsError::PurgeUnsupported);
        }
        let updated = repo::set_state(&mut tx, id, PluginState::Purged.as_str())
            .await
            .map_err(sqlx_err)?;
        audit::record(
            &mut tx,
            cx,
            "purge",
            id,
            PluginState::Maintenance.as_str(),
            PluginState::Purged.as_str(),
        )
        .await?;
        tx.commit().await.map_err(|e| db(&e))?;
        self.changed(&updated).await;
        if updated.tier == "content" {
            self.notify_content(cx, id).await;
        }
        Ok(Self::view(&catalog, &updated))
    }

    async fn purge_preview(&self, cx: &Ctx, id: &str) -> Result<PurgePreview, PluginsError> {
        gate(cx, true)?;
        let mut tx = self.begin(cx).await?;
        let rows = self.rows(&mut tx, true).await.map_err(sqlx_err)?;
        if !rows.iter().any(|r| r.id == id) {
            return Err(PluginsError::NotFound);
        }
        let catalog = self.catalog(&mut tx).await?;
        tx.rollback().await.map_err(|e| db(&e))?;
        let directory =
            if id != DIRECTORY_PLUGIN && catalog.requires_closure(id).contains(DIRECTORY_PLUGIN) {
                let previews = self.previews.get().ok_or(PluginsError::Unavailable)?;
                let mut preview = previews.directory(cx, id).await?;
                for keeper in &mut preview.kept_by {
                    keeper.name = catalog.display_name(&keeper.plugin);
                }
                Some(preview)
            } else {
                None
            };
        Ok(PurgePreview {
            plugin: id.to_owned(),
            directory,
        })
    }

    async fn content(&self, cx: &Ctx, id: &str) -> Result<ContentBundle, PluginsError> {
        self.content_view(cx, id).await
    }

    async fn program_log(
        &self,
        cx: &Ctx,
        id: &str,
        lines: usize,
    ) -> Result<Vec<String>, PluginsError> {
        gate_admin_read(cx)?;
        let mut tx = self.begin(cx).await?;
        let row = crate::process::repo::one(&mut tx, id)
            .await
            .map_err(sqlx_err)?;
        tx.rollback().await.map_err(|e| db(&e))?;
        let (Some(_), Some(programs)) = (row, self.programs.get()) else {
            return Err(PluginsError::NotFound);
        };
        let log = programs.log(id, lines).await;
        Ok(log.lines().map(str::to_owned).collect())
    }

    async fn availability(&self, cx: &Ctx) -> Result<Vec<PluginAvailability>, PluginsError> {
        gate_self(cx)?;
        let mut tx = self.begin(cx).await?;
        let rows = self.rows(&mut tx, false).await.map_err(sqlx_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            // Panels come from the installed manifest of an enabled service plugin only.
            let panels = if is_http_service(&r) && r.state == PluginState::Enabled.as_str() {
                repo::version_manifest(&mut tx, &r.id, &r.installed_version)
                    .await
                    .map_err(sqlx_err)?
                    .and_then(|v| serde_json::from_value::<Manifest>(v).ok())
                    .map(|m| panel_refs(&m))
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            out.push(PluginAvailability {
                state: PluginState::parse(&r.state).unwrap_or(PluginState::Disabled),
                id: r.id,
                panels,
            });
        }
        tx.rollback().await.map_err(|e| db(&e))?;
        Ok(out)
    }

    async fn prefs_list(&self, cx: &Ctx, id: &str) -> Result<Vec<PluginPref>, PluginsError> {
        gate_self(cx)?;
        self.require_plugin(cx, id).await?;
        self.deps.prefs.list(cx, id).await
    }

    async fn pref_put(
        &self,
        cx: &Ctx,
        id: &str,
        key: &str,
        value: serde_json::Value,
    ) -> Result<PluginPref, PluginsError> {
        gate_self(cx)?;
        self.require_plugin(cx, id).await?;
        check_key(key)?;
        let size = serde_json::to_vec(&value).map_or(usize::MAX, |v| v.len());
        if size > PREF_VALUE_MAX {
            return Err(invalid(
                "/value",
                "value_too_large",
                "A value is at most 16 KiB.",
            ));
        }
        self.deps.prefs.put(cx, id, key, value).await
    }

    async fn pref_delete(&self, cx: &Ctx, id: &str, key: &str) -> Result<(), PluginsError> {
        gate_self(cx)?;
        self.require_plugin(cx, id).await?;
        self.deps.prefs.delete(cx, id, key).await
    }

    async fn rotate_credentials(&self, cx: &Ctx, id: &str) -> Result<PluginView, PluginsError> {
        gate(cx, true)?;
        let mut tx = self.begin(cx).await?;
        repo::lock_installs(&mut tx).await.map_err(sqlx_err)?;
        let rows = self.rows(&mut tx, true).await.map_err(sqlx_err)?;
        let row = rows
            .iter()
            .find(|r| r.id == id)
            .ok_or(PluginsError::NotFound)?
            .clone();
        if !is_http_service(&row) {
            return Err(PluginsError::InvalidState("not_a_service_plugin"));
        }
        if row.state != PluginState::Enabled.as_str() {
            return Err(PluginsError::InvalidState("not_enabled"));
        }
        let catalog = self.catalog(&mut tx).await?;
        // The old token stops first; the new one is minted for the same approved permissions.
        self.revoke_credentials(cx, &mut tx, id).await?;
        let (creds, account) = self.mint_for_installed(cx, &mut tx, &row).await?;
        audit::record_details(
            &mut tx,
            cx,
            "rotate_credentials",
            wrapt_events::AuditOutcome::Success,
            serde_json::json!({"plugin": id, "token_prefix": creds.token_prefix}),
        )
        .await?;
        if let Err(e) = tx.commit().await {
            self.unmint(cx, account).await;
            return Err(db(&e));
        }
        let mut view = Self::view(&catalog, &row);
        view.credentials = Some(creds);
        Ok(view)
    }
}
