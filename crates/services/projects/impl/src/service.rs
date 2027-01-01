//! The registry service: [`Projects`] implements [`ProjectsService`] (the REST contract) and the
//! identity-facing [`ProjectsProvider`](wrapt_identity::ProjectsProvider) (see `provider.rs`).

use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use serde_json::json;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::{ModuleName, PrincipalKind, ProjectSet, Role, ScopeLevel};
use wrapt_core::{Ctx, FieldError, Version};
use wrapt_db::{Db, Tx};
use wrapt_events::{AuditCategory, Events};
use wrapt_projects_api::events::{
    MEMBER_ADDED, MEMBER_REMOVED, MEMBER_ROLE_CHANGED, MODULE_DISABLED, MODULE_ENABLED,
    PROJECT_ARCHIVED, PROJECT_CREATED, PROJECT_UPDATED,
};
use wrapt_projects_api::rules::{
    EXCLUSIVE_RESOURCE_KINDS, branch_name_ok, check_name, check_slug, currency_ok, github_repo_ok,
    resource_kind_ok,
};
use wrapt_projects_api::{
    ActivationReport, BindOutcome, ChangeCurrency, CurrencyGuards, DEFAULT_PROJECT_ID, Member,
    MemberAddedV1, MemberRemovedV1, MemberRoleChangedV1, ModuleAdoption, ModuleDisabledV1,
    ModuleEnabledV1, ModuleSetup, ModuleState, NewProject, NewResource, NotReady, PLATFORM_TABLES,
    PlatformReadiness, Project, ProjectArchivedV1, ProjectCreatedV1, ProjectId, ProjectPatch,
    ProjectRole, ProjectUpdatedV1, ProjectView, ProjectsError, ProjectsService, ResolvedProject,
    ResourceBinding, ResourceBindings, ResourceId, ResourcePatch,
};
use wrapt_settings::{GuardedWrite, Settings, SettingsError};

use crate::SCHEMA;
use crate::audit;
use crate::cache::PrincipalCache;
use crate::error::{db, fk_violation, internal, sqlx_err, unique_violation};
use crate::events::emit;
use crate::repo::{self, ProjectRow};
use crate::settings::ISOLATION;
use crate::startup::WorkspaceRoles;

/// What the registry needs from the process.
pub struct ProjectsDeps {
    /// The database.
    pub db: Db,
    /// The small pool the registry answers `ProjectDirectory` lookups from (PJ8i). It must not
    /// be the main pool: a writer holds a main-pool connection while it asks, and a lookup that
    /// needed a second main-pool connection could starve it.
    pub lookup_db: Db,
    /// The clock (system contexts of the provider and start-up passes).
    pub clock: Arc<dyn wrapt_core::Clock>,
    /// The event registry the registry's events are registered in.
    pub events: Events,
    /// The settings service (`projects.isolation` is read and, by activation, written).
    pub settings: Settings,
    /// Drops cached principals when memberships or switches change.
    pub cache: Arc<dyn PrincipalCache>,
    /// The currency guards modules register.
    pub guards: CurrencyGuards,
}

/// Which modules exist and which of them a project admin may switch (plan PJ1a decision 10): the
/// constant lives in the app crate and is passed in.
#[derive(Debug, Clone, Default)]
pub struct ProjectsConfig {
    /// Every module id of the manifest registry; each must report adoption before activation.
    pub modules: Vec<String>,
    /// The ids a project admin may switch off. Everything else is not switchable.
    pub switchable: Vec<String>,
}

pub(crate) struct Inner {
    pub(crate) deps: ProjectsDeps,
    pub(crate) config: ProjectsConfig,
    adoptions: RwLock<Vec<Arc<dyn ModuleAdoption>>>,
    platform: RwLock<Option<Arc<dyn PlatformReadiness>>>,
    roles: RwLock<Option<Arc<dyn WorkspaceRoles>>>,
    binding_guards: wrapt_projects_api::BindingGuards,
    /// Foundation plugins' module ids: on in every project, never listed or switched, and their
    /// `module_state` rows are ignored (ADR-0126 "Per project").
    foundations: RwLock<Vec<String>>,
    plugin_addresses: RwLock<Vec<String>>,
    /// The modules of the installed plugins: each can be switched off for a project.
    plugin_modules: RwLock<Vec<String>>,
}

/// The registry handle: cheap to clone.
#[derive(Clone)]
pub struct Projects {
    pub(crate) inner: Arc<Inner>,
}

impl std::fmt::Debug for Projects {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Projects").finish_non_exhaustive()
    }
}

/// Whether the caller is a workspace admin (or the platform itself).
fn is_workspace_admin(cx: &Ctx) -> bool {
    let p = cx.principal();
    p.kind == PrincipalKind::System || p.role == Role::Admin
}

fn refuse_agent(cx: &Ctx) -> Result<(), ProjectsError> {
    if cx.principal().kind == PrincipalKind::Agent || cx.principal().plugin_id.is_some() {
        return Err(ProjectsError::AgentUnsupported);
    }
    Ok(())
}

/// The credential gate of every registry call (ADR-0009, ADR-0112): agents are refused; a PAT or
/// service account needs the `wrapt` module at `read` for a read and at `admin` for a change
/// (the level `require_admin` asks of settings); a session has no scopes and passes.
fn gate(cx: &Ctx, write: bool) -> Result<(), ProjectsError> {
    refuse_agent(cx)?;
    let p = cx.principal();
    if p.kind == PrincipalKind::System {
        return Ok(());
    }
    if let Some(scopes) = &p.scopes {
        let level = if write {
            ScopeLevel::Admin
        } else {
            ScopeLevel::Read
        };
        let ok = "harness"
            .parse::<ModuleName>()
            .is_ok_and(|m| scopes.grants_module(m, level));
        if !ok {
            return Err(ProjectsError::Forbidden);
        }
    }
    Ok(())
}

/// Whether the credential's project restriction reaches `project` (a `prj:` narrowed token
/// reaches only its projects; everything else reaches all).
fn reaches(cx: &Ctx, project: Uuid) -> bool {
    cx.principal().projects.contains(project)
}

/// A credential narrowed to a list of projects may not do workspace-level work.
fn not_narrowed(cx: &Ctx) -> Result<(), ProjectsError> {
    if matches!(cx.principal().projects, ProjectSet::List(_)) {
        return Err(ProjectsError::Forbidden);
    }
    Ok(())
}

fn caller_user(cx: &Ctx) -> Option<Uuid> {
    let p = cx.principal();
    (p.kind != PrincipalKind::System).then(|| p.user_id.as_uuid())
}

fn invalid(pointer: &str, code: &str, message: &str) -> ProjectsError {
    ProjectsError::Invalid(vec![FieldError::new(pointer, code, message)])
}

impl Projects {
    /// A registry over `deps`.
    #[must_use]
    pub fn new(deps: ProjectsDeps, config: ProjectsConfig) -> Self {
        Self {
            inner: Arc::new(Inner {
                deps,
                config,
                adoptions: RwLock::new(Vec::new()),
                platform: RwLock::new(None),
                roles: RwLock::new(None),
                binding_guards: wrapt_projects_api::BindingGuards::default(),
                foundations: RwLock::new(Vec::new()),
                plugin_addresses: RwLock::new(Vec::new()),
                plugin_modules: RwLock::new(Vec::new()),
            }),
        }
    }

    /// Registers a module's adoption report for the rollout gate; replaces an earlier one for the
    /// same module.
    pub fn register_adoption(&self, adoption: Arc<dyn ModuleAdoption>) {
        let mut list = self
            .inner
            .adoptions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        list.retain(|a| a.module() != adoption.module());
        list.push(adoption);
    }

    /// Registers the platform tables' readiness report.
    pub fn set_platform_readiness(&self, readiness: Arc<dyn PlatformReadiness>) {
        *self
            .inner
            .platform
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(readiness);
    }

    /// Registers where workspace roles come from; without it no one can be made a project admin
    /// (the guest ceiling fails closed).
    pub fn set_workspace_roles(&self, roles: Arc<dyn WorkspaceRoles>) {
        *self
            .inner
            .roles
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(roles);
    }

    /// A workspace guest never administers: refuses the admin role for one (ADR-0009).
    async fn check_admin_candidate(
        &self,
        user: UserId,
        role: ProjectRole,
    ) -> Result<(), ProjectsError> {
        if role != ProjectRole::Admin {
            return Ok(());
        }
        let roles = self
            .inner
            .roles
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .ok_or_else(|| internal(&"the workspace roles are not registered"))?;
        match roles.role_of(user).await.map_err(|e| internal(&e))? {
            Some(Role::Guest) => Err(invalid(
                "/role",
                "guest_cannot_administer",
                "a workspace guest cannot be a project admin",
            )),
            _ => Ok(()),
        }
    }

    /// Whether `projects.isolation` is on in this process.
    #[must_use]
    pub fn isolation_on(&self) -> bool {
        self.inner.deps.settings.get(&ISOLATION)
    }

    /// The module ids a project admin may switch: the app's `SWITCHABLE` list, without the
    /// foundations, and the modules of the installed plugins.
    #[must_use]
    pub fn switchable_modules(&self) -> Vec<String> {
        let plugins = self.inner.plugin_modules.read();
        let plugins = plugins.unwrap_or_else(std::sync::PoisonError::into_inner);
        let built_in = &self.inner.config.switchable;
        built_in
            .iter()
            .chain(plugins.iter().filter(|m| !built_in.contains(m)))
            .filter(|m| !self.is_foundation(m))
            .cloned()
            .collect()
    }

    /// Declares the foundation plugins' module ids (the composition root, from the plugin
    /// catalog): a foundation is on in every project while its plugin is enabled, so it is not
    /// listed or switchable and its `module_state` rows are ignored (ADR-0126 "Per project").
    pub fn set_foundations(&self, ids: Vec<String>) {
        *self
            .inner
            .foundations
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = ids;
    }

    /// Declares the first parts of the installed plugins' paths (the composition root, whenever
    /// they change): no project may take one of them as its slug, as with the reserved words.
    pub fn set_plugin_addresses(&self, addresses: Vec<String>) {
        *self
            .inner
            .plugin_addresses
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = addresses;
    }

    /// Declares the modules of the installed plugins (the composition root, whenever they change).
    pub fn set_plugin_modules(&self, modules: Vec<String>) {
        *self
            .inner
            .plugin_modules
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = modules;
    }

    /// [`check_slug`], and the slug is not the address of an installed plugin.
    fn check_new_slug(&self, slug: &str) -> Result<(), FieldError> {
        check_slug(slug, "/slug")?;
        let taken = self
            .inner
            .plugin_addresses
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .any(|address| address == slug);
        if taken {
            return Err(FieldError::new(
                "/slug",
                "reserved_slug",
                "an installed plugin has its pages at this address",
            ));
        }
        Ok(())
    }

    pub(crate) fn is_foundation(&self, module: &str) -> bool {
        self.inner
            .foundations
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .any(|m| m == module)
    }

    /// The `(module, project)` pairs switched off, without the foundations' rows.
    pub(crate) fn without_foundations(&self, off: Vec<(String, Uuid)>) -> Vec<(String, Uuid)> {
        off.into_iter()
            .filter(|(m, _)| !self.is_foundation(m))
            .collect()
    }

    /// The resource-binding guards modules register (`BindingGuards::register`).
    #[must_use]
    pub fn binding_guards(&self) -> wrapt_projects_api::BindingGuards {
        self.inner.binding_guards.clone()
    }

    /// The currency guards modules register (`CurrencyGuards::register`).
    #[must_use]
    pub fn guards(&self) -> CurrencyGuards {
        self.inner.deps.guards.clone()
    }

    pub(crate) fn clock(&self) -> Arc<dyn wrapt_core::Clock> {
        self.inner.deps.clock.clone()
    }

    pub(crate) fn db(&self) -> &Db {
        &self.inner.deps.db
    }

    /// A transaction on the lookup pool, for the directory's read-only answers.
    pub(crate) async fn lookup_begin(&self, cx: &Ctx) -> Result<Tx, ProjectsError> {
        Tx::begin(&self.inner.deps.lookup_db, SCHEMA, cx)
            .await
            .map_err(|e| db(&e))
    }

    pub(crate) async fn begin(&self, cx: &Ctx) -> Result<Tx, ProjectsError> {
        Tx::begin(self.db(), SCHEMA, cx).await.map_err(|e| db(&e))
    }

    async fn commit(tx: Tx) -> Result<(), ProjectsError> {
        tx.commit().await.map_err(|e| db(&e))
    }

    async fn end_read(tx: Tx) -> Result<(), ProjectsError> {
        tx.rollback().await.map_err(|e| db(&e))
    }

    /// The caller's role in `project`, `None` when not a member.
    async fn role_in(
        tx: &mut Tx,
        cx: &Ctx,
        project: Uuid,
    ) -> Result<Option<ProjectRole>, ProjectsError> {
        let Some(user) = caller_user(cx) else {
            return Ok(None);
        };
        Ok(repo::member(tx, project, user)
            .await
            .map_err(sqlx_err)?
            .map(|m| m.role()))
    }

    /// Loads `project` for a caller who must be able to see it: a member or a workspace admin.
    async fn visible(
        tx: &mut Tx,
        cx: &Ctx,
        project: ProjectId,
        lock: bool,
    ) -> Result<(ProjectRow, Option<ProjectRole>), ProjectsError> {
        let row = repo::project_by_id(tx, project.as_uuid(), lock)
            .await
            .map_err(sqlx_err)?
            .ok_or(ProjectsError::NotFound)?;
        if !reaches(cx, row.id) {
            return Err(ProjectsError::NotFound);
        }
        let role = Self::role_in(tx, cx, row.id).await?;
        if role.is_none() && !is_workspace_admin(cx) {
            return Err(ProjectsError::NotFound);
        }
        Ok((row, role))
    }

    /// As [`visible`](Self::visible), then the caller must be a project admin or workspace admin.
    async fn manageable(
        tx: &mut Tx,
        cx: &Ctx,
        project: ProjectId,
        lock: bool,
    ) -> Result<ProjectRow, ProjectsError> {
        let (row, role) = Self::visible(tx, cx, project, lock).await?;
        // A stored admin role counts only for someone who is not a workspace guest (ADR-0009).
        let project_admin = role == Some(ProjectRole::Admin) && cx.principal().role != Role::Guest;
        if !is_workspace_admin(cx) && !project_admin {
            return Err(ProjectsError::Forbidden);
        }
        Ok(row)
    }

    fn writable(row: &ProjectRow) -> Result<(), ProjectsError> {
        if row.archived() {
            return Err(ProjectsError::Archived);
        }
        Ok(())
    }

    fn require_isolation_for(&self, project: Uuid) -> Result<(), ProjectsError> {
        if !self.isolation_on() && project != DEFAULT_PROJECT_ID {
            return Err(ProjectsError::IsolationOff);
        }
        Ok(())
    }

    fn is_switchable(&self, module: &str) -> bool {
        self.switchable_modules().iter().any(|m| m == module)
    }

    fn is_registered(&self, module: &str) -> bool {
        self.inner.config.modules.iter().any(|m| m == module) || self.is_switchable(module)
    }

    fn adoption_for(&self, module: &str) -> Option<Arc<dyn ModuleAdoption>> {
        self.inner
            .adoptions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find(|a| a.module() == module)
            .cloned()
    }

    fn platform_readiness(&self) -> Option<Arc<dyn PlatformReadiness>> {
        self.inner
            .platform
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// What is not ready for activation (empty when ready).
    pub(crate) async fn not_ready(&self) -> Vec<NotReady> {
        let mut out = Vec::new();
        for module in &self.inner.config.modules {
            let item = |reason: &str| NotReady {
                what: module.clone(),
                reason: reason.to_owned(),
            };
            let Some(adoption) = self.adoption_for(module) else {
                out.push(item("not_reported"));
                continue;
            };
            match adoption.project_adopted().await {
                Err(error) => {
                    tracing::warn!(%module, %error, "adoption check failed");
                    out.push(item("check_failed"));
                }
                Ok(false) => out.push(item("not_adopted")),
                Ok(true) => match adoption.count_unscoped().await {
                    Err(error) => {
                        tracing::warn!(%module, %error, "unscoped count failed");
                        out.push(item("check_failed"));
                    }
                    Ok(n) if n > 0 => out.push(item("unscoped_rows")),
                    Ok(_) => {}
                },
            }
        }
        match self.platform_readiness() {
            None => out.extend(PLATFORM_TABLES.iter().map(|t| NotReady {
                what: (*t).to_owned(),
                reason: "not_reported".to_owned(),
            })),
            Some(readiness) => match readiness.not_ready().await {
                Err(error) => {
                    tracing::warn!(%error, "platform readiness check failed");
                    out.push(NotReady {
                        what: "platform".to_owned(),
                        reason: "check_failed".to_owned(),
                    });
                }
                Ok(tables) => out.extend(tables.into_iter().map(|t| NotReady {
                    what: t,
                    reason: "not_done".to_owned(),
                })),
            },
        }
        out
    }

    fn module_state_default(row: &ProjectRow, module: &str) -> ModuleState {
        ModuleState {
            project_id: ProjectId::from_uuid(row.id),
            module: module.to_owned(),
            enabled: true,
            changed_by: None,
            changed_at: row.created_at,
            setup: None,
        }
    }

    /// The state of one module with its setup, read in `tx`.
    async fn module_state(
        tx: &mut Tx,
        row: &ProjectRow,
        module: &str,
    ) -> Result<ModuleState, ProjectsError> {
        let rows = repo::module_rows(tx, row.id).await.map_err(sqlx_err)?;
        let setups = repo::module_setups(tx, &[row.id]).await.map_err(sqlx_err)?;
        Ok(Self::joined_state(row, module, &rows, &setups))
    }

    fn joined_state(
        row: &ProjectRow,
        module: &str,
        rows: &[repo::ModuleRow],
        setups: &[repo::ModuleSetupRow],
    ) -> ModuleState {
        let mut state = rows.iter().find(|r| r.module == module).map_or_else(
            || Self::module_state_default(row, module),
            repo::ModuleRow::dto,
        );
        state.setup = setups
            .iter()
            .find(|s| s.module == module)
            .and_then(repo::ModuleSetupRow::outcome);
        state
    }

    /// The setups finished or skipped in `projects`, for the answer the app starts from. The
    /// caller passes projects it may see (`list`).
    ///
    /// # Errors
    /// `AgentUnsupported`, `Forbidden`, a store failure.
    pub async fn module_setups(
        &self,
        cx: &Ctx,
        projects: &[ProjectId],
    ) -> Result<Vec<(ProjectId, String, ModuleSetup)>, ProjectsError> {
        gate(cx, false)?;
        let ids: Vec<Uuid> = projects.iter().map(ProjectId::as_uuid).collect();
        let mut tx = self.begin(cx).await?;
        let rows = repo::module_setups(&mut tx, &ids).await.map_err(sqlx_err)?;
        Self::end_read(tx).await?;
        Ok(rows
            .into_iter()
            .filter_map(|r| {
                let outcome = r.outcome()?;
                Some((ProjectId::from_uuid(r.project_id), r.module, outcome))
            })
            .collect())
    }
}

#[async_trait]
impl ProjectsService for Projects {
    async fn list(&self, cx: &Ctx, all: bool) -> Result<Vec<ProjectView>, ProjectsError> {
        gate(cx, false)?;
        if all && !is_workspace_admin(cx) {
            return Err(ProjectsError::Forbidden);
        }
        let mut tx = self.begin(cx).await?;
        let rows = repo::list_projects(&mut tx).await.map_err(sqlx_err)?;
        let memberships = match caller_user(cx) {
            Some(user) => repo::memberships_of(&mut tx, user)
                .await
                .map_err(sqlx_err)?,
            None => Vec::new(),
        };
        let off = self.without_foundations(repo::all_off(&mut tx).await.map_err(sqlx_err)?);
        Self::end_read(tx).await?;
        let out = rows
            .into_iter()
            .filter_map(|row| {
                let role = memberships
                    .iter()
                    .find(|m| m.project_id == row.id)
                    .map(repo::MemberRow::role);
                let visible = if !reaches(cx, row.id) {
                    false
                } else if all {
                    true
                } else {
                    role.is_some() && !row.archived()
                };
                visible.then(|| ProjectView {
                    modules_off: off
                        .iter()
                        .filter(|(_, p)| *p == row.id)
                        .map(|(m, _)| m.clone())
                        .collect(),
                    project: row.dto(),
                    role,
                })
            })
            .collect();
        Ok(out)
    }

    async fn resolve(&self, cx: &Ctx, key: &str) -> Result<ResolvedProject, ProjectsError> {
        gate(cx, false)?;
        let mut tx = self.begin(cx).await?;
        let mut renamed_from = None;
        let row = if let Ok(id) = key.parse::<Uuid>() {
            repo::project_by_id(&mut tx, id, false)
                .await
                .map_err(sqlx_err)?
        } else {
            match repo::project_by_slug(&mut tx, key)
                .await
                .map_err(sqlx_err)?
            {
                Some(row) => Some(row),
                None => {
                    let old = repo::project_by_old_slug(&mut tx, key)
                        .await
                        .map_err(sqlx_err)?;
                    if old.is_some() {
                        renamed_from = Some(key.to_owned());
                    }
                    old
                }
            }
        };
        let row = row.ok_or(ProjectsError::NotFound)?;
        let role = Self::role_in(&mut tx, cx, row.id).await?;
        Self::end_read(tx).await?;
        if !reaches(cx, row.id) || (role.is_none() && !is_workspace_admin(cx)) {
            return Err(ProjectsError::NotFound);
        }
        Ok(ResolvedProject {
            project: row.dto(),
            renamed_from,
        })
    }

    async fn create(&self, cx: &Ctx, req: NewProject) -> Result<Project, ProjectsError> {
        gate(cx, true)?;
        not_narrowed(cx)?;
        if !is_workspace_admin(cx) {
            return Err(ProjectsError::Forbidden);
        }
        let mut problems = Vec::new();
        if let Err(e) = self.check_new_slug(&req.slug) {
            problems.push(e);
        }
        if let Err(e) = check_name(&req.name, "/name") {
            problems.push(e);
        }
        let currency = req.currency.clone().unwrap_or_else(|| "USD".to_owned());
        if !currency_ok(&currency) {
            problems.push(FieldError::new(
                "/currency",
                "invalid_currency",
                "a currency is three capital letters",
            ));
        }
        if req.description.chars().count() > 2000 {
            problems.push(FieldError::new(
                "/description",
                "too_long",
                "at most 2000 characters",
            ));
        }
        if !problems.is_empty() {
            return Err(ProjectsError::Invalid(problems));
        }
        let mut tx = self.begin(cx).await?;
        // Serialize creators and the first-project rule on the Default row.
        repo::project_by_id(&mut tx, DEFAULT_PROJECT_ID, true)
            .await
            .map_err(sqlx_err)?;
        if !self.isolation_on() && repo::count_projects(&mut tx).await.map_err(sqlx_err)? >= 1 {
            return Err(ProjectsError::IsolationOff);
        }
        repo::lock_slugs(&mut tx, &[&req.slug])
            .await
            .map_err(sqlx_err)?;
        if repo::slug_in_history(&mut tx, &req.slug)
            .await
            .map_err(sqlx_err)?
            .is_some()
        {
            return Err(ProjectsError::Taken("slug"));
        }
        let now = cx.now();
        let id = Uuid::now_v7();
        let name = req.name.trim().to_owned();
        let row = match repo::insert_project(
            &mut tx,
            id,
            &req.slug,
            &name,
            &req.description,
            &currency,
            now,
        )
        .await
        {
            Ok(row) => row,
            Err(e) => {
                return Err(match unique_violation(&e).as_deref() {
                    Some("project_slug_key") => ProjectsError::Taken("slug"),
                    Some("project_name_key") => ProjectsError::Taken("name"),
                    _ => sqlx_err(e),
                });
            }
        };
        emit(
            &self.inner.deps.events,
            &mut tx,
            PROJECT_CREATED,
            id,
            Some(row.version()),
            &ProjectCreatedV1 {
                project_id: id,
                slug: row.slug.clone(),
                currency: row.currency.clone(),
            },
        )
        .await?;
        if let Some(user) = caller_user(cx) {
            repo::insert_member(&mut tx, id, user, ProjectRole::Admin, Some(user), now)
                .await
                .map_err(sqlx_err)?;
            emit(
                &self.inner.deps.events,
                &mut tx,
                MEMBER_ADDED,
                id,
                None,
                &MemberAddedV1 {
                    project_id: id,
                    user_id: user,
                    role: "admin".to_owned(),
                },
            )
            .await?;
        }
        audit::record(
            &mut tx,
            cx,
            AuditCategory::DomainWrite,
            "projects.project.create",
            id,
            json!({"project_id": id.to_string(), "currency": currency}),
        )
        .await?;
        Self::commit(tx).await?;
        Ok(row.dto())
    }

    async fn update(
        &self,
        cx: &Ctx,
        project: ProjectId,
        expected: Option<Version>,
        patch: ProjectPatch,
    ) -> Result<Project, ProjectsError> {
        gate(cx, true)?;
        let mut tx = self.begin(cx).await?;
        let row = Self::manageable(&mut tx, cx, project, true).await?;
        Self::writable(&row)?;
        if let Some(expected) = expected
            && expected != row.version()
        {
            return Err(ProjectsError::VersionConflict {
                current: row.version(),
            });
        }
        let mut problems = Vec::new();
        let mut changed = Vec::new();
        let slug = match &patch.slug {
            Some(s) if *s != row.slug => {
                if let Err(e) = self.check_new_slug(s) {
                    problems.push(e);
                }
                changed.push("slug".to_owned());
                s.clone()
            }
            _ => row.slug.clone(),
        };
        let name = match &patch.name {
            Some(n) if n.trim() != row.name => {
                if let Err(e) = check_name(n, "/name") {
                    problems.push(e);
                }
                changed.push("name".to_owned());
                n.trim().to_owned()
            }
            _ => row.name.clone(),
        };
        let description = match &patch.description {
            Some(d) if *d != row.description => {
                if d.chars().count() > 2000 {
                    problems.push(FieldError::new(
                        "/description",
                        "too_long",
                        "at most 2000 characters",
                    ));
                }
                changed.push("description".to_owned());
                d.clone()
            }
            _ => row.description.clone(),
        };
        if !problems.is_empty() {
            return Err(ProjectsError::Invalid(problems));
        }
        if changed.is_empty() {
            Self::end_read(tx).await?;
            return Ok(row.dto());
        }
        let now = cx.now();
        if slug != row.slug {
            repo::lock_slugs(&mut tx, &[&row.slug, &slug])
                .await
                .map_err(sqlx_err)?;
            match repo::slug_in_history(&mut tx, &slug)
                .await
                .map_err(sqlx_err)?
            {
                Some(owner) if owner != row.id => return Err(ProjectsError::Taken("slug")),
                Some(_) => repo::delete_slug_history(&mut tx, &slug, row.id)
                    .await
                    .map_err(sqlx_err)?,
                None => {}
            }
            repo::insert_slug_history(&mut tx, &row.slug, row.id, now)
                .await
                .map_err(sqlx_err)?;
        }
        let updated =
            match repo::update_project(&mut tx, row.id, &slug, &name, &description, now).await {
                Ok(r) => r,
                Err(e) => {
                    return Err(match unique_violation(&e).as_deref() {
                        Some("project_slug_key") => ProjectsError::Taken("slug"),
                        Some("project_name_key") => ProjectsError::Taken("name"),
                        _ => sqlx_err(e),
                    });
                }
            };
        emit(
            &self.inner.deps.events,
            &mut tx,
            PROJECT_UPDATED,
            row.id,
            Some(updated.version()),
            &ProjectUpdatedV1 {
                project_id: row.id,
                slug: updated.slug.clone(),
                changed: changed.clone(),
            },
        )
        .await?;
        audit::record(
            &mut tx,
            cx,
            AuditCategory::DomainWrite,
            "projects.project.update",
            row.id,
            json!({"project_id": row.id.to_string(), "fields": changed}),
        )
        .await?;
        Self::commit(tx).await?;
        Ok(updated.dto())
    }

    async fn archive(&self, cx: &Ctx, project: ProjectId) -> Result<Project, ProjectsError> {
        self.set_archived(cx, project, true).await
    }

    async fn restore(&self, cx: &Ctx, project: ProjectId) -> Result<Project, ProjectsError> {
        self.set_archived(cx, project, false).await
    }

    async fn members(&self, cx: &Ctx, project: ProjectId) -> Result<Vec<Member>, ProjectsError> {
        gate(cx, false)?;
        let mut tx = self.begin(cx).await?;
        let (row, _) = Self::visible(&mut tx, cx, project, false).await?;
        let rows = repo::members(&mut tx, row.id).await.map_err(sqlx_err)?;
        Self::end_read(tx).await?;
        Ok(rows.iter().map(repo::MemberRow::dto).collect())
    }

    async fn add_member(
        &self,
        cx: &Ctx,
        project: ProjectId,
        user: UserId,
        role: ProjectRole,
    ) -> Result<Member, ProjectsError> {
        gate(cx, true)?;
        self.check_admin_candidate(user, role).await?;
        let mut tx = self.begin(cx).await?;
        let row = Self::manageable(&mut tx, cx, project, true).await?;
        Self::writable(&row)?;
        self.require_isolation_for(row.id)?;
        let added = match repo::insert_member(
            &mut tx,
            row.id,
            user.as_uuid(),
            role,
            caller_user(cx),
            cx.now(),
        )
        .await
        {
            Ok(m) => m,
            Err(e) if unique_violation(&e).is_some() => return Err(ProjectsError::AlreadyMember),
            Err(e) if fk_violation(&e) => {
                return Err(invalid("/user_id", "unknown_user", "no such user"));
            }
            Err(e) => return Err(sqlx_err(e)),
        };
        emit(
            &self.inner.deps.events,
            &mut tx,
            MEMBER_ADDED,
            row.id,
            None,
            &MemberAddedV1 {
                project_id: row.id,
                user_id: user.as_uuid(),
                role: role.as_str().to_owned(),
            },
        )
        .await?;
        audit::record(
            &mut tx,
            cx,
            AuditCategory::Security,
            "projects.member.add",
            row.id,
            json!({"project_id": row.id.to_string(), "user_id": user.to_string(), "role": role.as_str()}),
        )
        .await?;
        Self::commit(tx).await?;
        Ok(added.dto())
    }

    async fn set_member_role(
        &self,
        cx: &Ctx,
        project: ProjectId,
        user: UserId,
        role: ProjectRole,
    ) -> Result<Member, ProjectsError> {
        gate(cx, true)?;
        self.check_admin_candidate(user, role).await?;
        let mut tx = self.begin(cx).await?;
        let row = Self::manageable(&mut tx, cx, project, true).await?;
        Self::writable(&row)?;
        self.require_isolation_for(row.id)?;
        let current = repo::member(&mut tx, row.id, user.as_uuid())
            .await
            .map_err(sqlx_err)?
            .ok_or(ProjectsError::NotFound)?;
        if current.role() == role {
            Self::end_read(tx).await?;
            return Ok(current.dto());
        }
        if current.role() == ProjectRole::Admin
            && repo::count_admins(&mut tx, row.id)
                .await
                .map_err(sqlx_err)?
                <= 1
        {
            return Err(ProjectsError::LastAdmin);
        }
        let updated = repo::update_member_role(&mut tx, row.id, user.as_uuid(), role)
            .await
            .map_err(sqlx_err)?;
        emit(
            &self.inner.deps.events,
            &mut tx,
            MEMBER_ROLE_CHANGED,
            row.id,
            None,
            &MemberRoleChangedV1 {
                project_id: row.id,
                user_id: user.as_uuid(),
                from: current.role().as_str().to_owned(),
                to: role.as_str().to_owned(),
            },
        )
        .await?;
        audit::record(
            &mut tx,
            cx,
            AuditCategory::Security,
            "projects.member.role",
            row.id,
            json!({
                "project_id": row.id.to_string(), "user_id": user.to_string(),
                "from": current.role().as_str(), "to": role.as_str()
            }),
        )
        .await?;
        Self::commit(tx).await?;
        Ok(updated.dto())
    }

    async fn remove_member(
        &self,
        cx: &Ctx,
        project: ProjectId,
        user: UserId,
    ) -> Result<(), ProjectsError> {
        gate(cx, true)?;
        let mut tx = self.begin(cx).await?;
        let row = Self::manageable(&mut tx, cx, project, true).await?;
        Self::writable(&row)?;
        self.require_isolation_for(row.id)?;
        let current = repo::member(&mut tx, row.id, user.as_uuid())
            .await
            .map_err(sqlx_err)?
            .ok_or(ProjectsError::NotFound)?;
        if current.role() == ProjectRole::Admin
            && repo::count_admins(&mut tx, row.id)
                .await
                .map_err(sqlx_err)?
                <= 1
        {
            return Err(ProjectsError::LastAdmin);
        }
        repo::delete_member(&mut tx, row.id, user.as_uuid())
            .await
            .map_err(sqlx_err)?;
        emit(
            &self.inner.deps.events,
            &mut tx,
            MEMBER_REMOVED,
            row.id,
            None,
            &MemberRemovedV1 {
                project_id: row.id,
                user_id: user.as_uuid(),
            },
        )
        .await?;
        audit::record(
            &mut tx,
            cx,
            AuditCategory::Security,
            "projects.member.remove",
            row.id,
            json!({"project_id": row.id.to_string(), "user_id": user.to_string()}),
        )
        .await?;
        Self::commit(tx).await
    }

    async fn modules(
        &self,
        cx: &Ctx,
        project: ProjectId,
    ) -> Result<Vec<ModuleState>, ProjectsError> {
        gate(cx, false)?;
        let mut tx = self.begin(cx).await?;
        let (row, _) = Self::visible(&mut tx, cx, project, false).await?;
        let rows = repo::module_rows(&mut tx, row.id).await.map_err(sqlx_err)?;
        let setups = repo::module_setups(&mut tx, &[row.id])
            .await
            .map_err(sqlx_err)?;
        Self::end_read(tx).await?;
        let mut out: Vec<ModuleState> = self
            .switchable_modules()
            .iter()
            .map(|m| Self::joined_state(&row, m, &rows, &setups))
            .collect();
        out.sort_by(|a, b| a.module.cmp(&b.module));
        Ok(out)
    }

    async fn set_module(
        &self,
        cx: &Ctx,
        project: ProjectId,
        module: &str,
        enabled: bool,
    ) -> Result<ModuleState, ProjectsError> {
        gate(cx, true)?;
        let mut tx = self.begin(cx).await?;
        let row = Self::manageable(&mut tx, cx, project, true).await?;
        Self::writable(&row)?;
        if !self.isolation_on() {
            return Err(ProjectsError::IsolationOff);
        }
        if !self.is_registered(module) {
            return Err(ProjectsError::NotFound);
        }
        if !self.is_switchable(module) {
            return Err(ProjectsError::ModuleNotSwitchable);
        }
        let rows = repo::module_rows(&mut tx, row.id).await.map_err(sqlx_err)?;
        let current = rows.iter().find(|r| r.module == module);
        if current.is_none_or(|r| r.enabled) == enabled {
            // Already in that state: no change, no event.
            let state = Self::module_state(&mut tx, &row, module).await?;
            Self::end_read(tx).await?;
            return Ok(state);
        }
        repo::upsert_module(&mut tx, row.id, module, enabled, caller_user(cx), cx.now())
            .await
            .map_err(sqlx_err)?;
        let (event, action) = if enabled {
            (MODULE_ENABLED, "projects.module.enable")
        } else {
            (MODULE_DISABLED, "projects.module.disable")
        };
        if enabled {
            emit(
                &self.inner.deps.events,
                &mut tx,
                event,
                row.id,
                None,
                &ModuleEnabledV1 {
                    project_id: row.id,
                    module: module.to_owned(),
                },
            )
            .await?;
        } else {
            emit(
                &self.inner.deps.events,
                &mut tx,
                event,
                row.id,
                None,
                &ModuleDisabledV1 {
                    project_id: row.id,
                    module: module.to_owned(),
                },
            )
            .await?;
        }
        audit::record(
            &mut tx,
            cx,
            AuditCategory::Security,
            action,
            row.id,
            json!({"project_id": row.id.to_string(), "module": module}),
        )
        .await?;
        let state = Self::module_state(&mut tx, &row, module).await?;
        Self::commit(tx).await?;
        Ok(state)
    }

    async fn finish_module_setup(
        &self,
        cx: &Ctx,
        project: ProjectId,
        module: &str,
        outcome: ModuleSetup,
    ) -> Result<ModuleState, ProjectsError> {
        gate(cx, true)?;
        let mut tx = self.begin(cx).await?;
        let row = Self::manageable(&mut tx, cx, project, true).await?;
        Self::writable(&row)?;
        if !self.is_registered(module) {
            return Err(ProjectsError::NotFound);
        }
        if !self.is_switchable(module) {
            return Err(ProjectsError::ModuleNotSwitchable);
        }
        let changed =
            repo::upsert_module_setup(&mut tx, row.id, module, outcome, caller_user(cx), cx.now())
                .await
                .map_err(sqlx_err)?;
        let state = Self::module_state(&mut tx, &row, module).await?;
        if !changed {
            Self::end_read(tx).await?;
            return Ok(state);
        }
        audit::record(
            &mut tx,
            cx,
            AuditCategory::Security,
            "projects.module.setup",
            row.id,
            json!({
                "project_id": row.id.to_string(),
                "module": module,
                "outcome": outcome.as_str(),
            }),
        )
        .await?;
        Self::commit(tx).await?;
        Ok(state)
    }

    async fn resources(
        &self,
        cx: &Ctx,
        project: ProjectId,
    ) -> Result<Vec<ResourceBinding>, ProjectsError> {
        gate(cx, false)?;
        let mut tx = self.begin(cx).await?;
        let (row, _) = Self::visible(&mut tx, cx, project, false).await?;
        let rows = repo::resources(&mut tx, row.id).await.map_err(sqlx_err)?;
        Self::end_read(tx).await?;
        Ok(rows.iter().map(repo::ResourceRow::dto).collect())
    }

    async fn bind_resource(
        &self,
        cx: &Ctx,
        project: ProjectId,
        req: NewResource,
    ) -> Result<ResourceBinding, ProjectsError> {
        gate(cx, true)?;
        let mut problems = Vec::new();
        if !resource_kind_ok(&req.kind) {
            problems.push(FieldError::new(
                "/kind",
                "invalid_kind",
                "a kind is 2 to 40 characters",
            ));
        }
        let ext = req.external_id.trim();
        if ext.is_empty() || ext.chars().count() > 300 {
            problems.push(FieldError::new(
                "/external_id",
                "invalid_external_id",
                "an external id is 1 to 300 characters",
            ));
        }
        if req.label.as_ref().is_some_and(|l| l.chars().count() > 200) {
            problems.push(FieldError::new(
                "/label",
                "too_long",
                "at most 200 characters",
            ));
        }
        let mut config = req.config.clone().unwrap_or_else(|| json!({}));
        if !config.is_object() || config.to_string().len() > 8192 {
            problems.push(FieldError::new(
                "/config",
                "invalid_config",
                "the configuration is an object of at most 8 KB",
            ));
        }
        if req.kind == "github_repo" {
            // `external_id` = `owner/name`; `config.base_branch` defaults to `main`.
            if !github_repo_ok(ext) {
                problems.push(FieldError::new(
                    "/external_id",
                    "invalid_external_id",
                    "a repository is `owner/name`",
                ));
            }
            if let Some(map) = config.as_object_mut() {
                match map.get("base_branch") {
                    None => {
                        map.insert("base_branch".to_owned(), json!("main"));
                    }
                    Some(b) if b.as_str().is_some_and(branch_name_ok) => {}
                    Some(_) => problems.push(FieldError::new(
                        "/config/base_branch",
                        "invalid_branch",
                        "a branch name such as `main`",
                    )),
                }
            }
        }
        if !problems.is_empty() {
            return Err(ProjectsError::Invalid(problems));
        }
        let mut tx = self.begin(cx).await?;
        let row = Self::manageable(&mut tx, cx, project, true).await?;
        Self::writable(&row)?;
        if EXCLUSIVE_RESOURCE_KINDS.contains(&req.kind.as_str())
            && repo::bound_elsewhere(&mut tx, row.id, &req.kind, ext)
                .await
                .map_err(sqlx_err)?
        {
            return Err(ProjectsError::ResourceInUse);
        }
        for guard in self.inner.binding_guards.of_kind(&req.kind) {
            match guard.blocks_bind(row.id, ext).await {
                Ok(None) => {}
                Ok(Some(_)) => return Err(ProjectsError::ResourceInUse),
                Err(error) => return Err(internal(&error)),
            }
        }
        let id = Uuid::now_v7();
        let bound = match repo::insert_resource(
            &mut tx,
            id,
            row.id,
            &req.kind,
            ext,
            req.connection_id,
            req.label.as_deref(),
            &config,
            caller_user(cx),
            cx.now(),
        )
        .await
        {
            Ok(b) => b,
            Err(e) => {
                return Err(match unique_violation(&e).as_deref() {
                    // Another project bound it first, between the check above and this insert.
                    Some("resource_binding_exclusive_key") => ProjectsError::ResourceInUse,
                    Some(_) => ProjectsError::ResourceExists,
                    None => sqlx_err(e),
                });
            }
        };
        audit::record(
            &mut tx,
            cx,
            AuditCategory::DomainWrite,
            "projects.resource.bind",
            row.id,
            json!({"project_id": row.id.to_string(), "resource_id": id.to_string(), "kind": req.kind}),
        )
        .await?;
        Self::commit(tx).await?;
        Ok(bound.dto())
    }

    async fn update_resource(
        &self,
        cx: &Ctx,
        project: ProjectId,
        id: ResourceId,
        expected: Option<Version>,
        patch: ResourcePatch,
    ) -> Result<ResourceBinding, ProjectsError> {
        gate(cx, true)?;
        let mut problems: Vec<FieldError> = patch
            .unsupported_fields
            .iter()
            .map(|f| {
                FieldError::new(
                    format!("/{f}"),
                    "not_editable",
                    "only `config.base_branch` can be edited",
                )
            })
            .collect();
        let mut branch = None;
        match &patch.config {
            None if problems.is_empty() => problems.push(FieldError::new(
                "/config",
                "required",
                "send `config.base_branch`",
            )),
            None => {}
            Some(c) => match c.as_object() {
                Some(m) if m.len() == 1 && m.contains_key("base_branch") => {
                    match m["base_branch"].as_str().filter(|b| branch_name_ok(b)) {
                        Some(b) => branch = Some(b.to_owned()),
                        None => problems.push(FieldError::new(
                            "/config/base_branch",
                            "invalid_branch",
                            "a branch name such as `main`",
                        )),
                    }
                }
                _ => problems.push(FieldError::new(
                    "/config",
                    "not_editable",
                    "only `config.base_branch` can be edited",
                )),
            },
        }
        let mut tx = self.begin(cx).await?;
        let row = Self::manageable(&mut tx, cx, project, true).await?;
        Self::writable(&row)?;
        let current = repo::resource_for_update(&mut tx, row.id, id.as_uuid())
            .await
            .map_err(sqlx_err)?
            .ok_or(ProjectsError::NotFound)?;
        if let Some(expected) = expected
            && expected.get() != current.version
        {
            return Err(ProjectsError::VersionConflict {
                current: current.dto().version,
            });
        }
        if current.kind != "github_repo" && problems.is_empty() {
            problems.push(FieldError::new(
                "/config",
                "not_editable",
                "only a `github_repo` binding has an editable base branch",
            ));
        }
        let Some(branch) = branch.filter(|_| problems.is_empty()) else {
            return Err(ProjectsError::Invalid(problems));
        };
        let mut config = current.config.clone();
        if let Some(map) = config.as_object_mut() {
            map.insert("base_branch".to_owned(), json!(branch));
        }
        let updated = repo::update_resource_config(&mut tx, current.id, &config)
            .await
            .map_err(sqlx_err)?;
        audit::record(
            &mut tx,
            cx,
            AuditCategory::DomainWrite,
            "projects.resource.update",
            row.id,
            json!({
                "project_id": row.id.to_string(),
                "resource_id": id.to_string(),
                "kind": current.kind,
                "base_branch": branch,
            }),
        )
        .await?;
        Self::commit(tx).await?;
        Ok(updated.dto())
    }

    async fn unbind_resource(
        &self,
        cx: &Ctx,
        project: ProjectId,
        id: ResourceId,
    ) -> Result<(), ProjectsError> {
        gate(cx, true)?;
        let mut tx = self.begin(cx).await?;
        let row = Self::manageable(&mut tx, cx, project, true).await?;
        Self::writable(&row)?;
        if let Some(current) = repo::resource_for_update(&mut tx, row.id, id.as_uuid())
            .await
            .map_err(sqlx_err)?
        {
            for guard in self.inner.binding_guards.of_kind(&current.kind) {
                match guard.blocks_unbind(row.id, &current.external_id).await {
                    Ok(None) => {}
                    Ok(Some(_)) => return Err(ProjectsError::ResourceInUse),
                    Err(error) => return Err(internal(&error)),
                }
            }
        }
        let gone = repo::delete_resource(&mut tx, row.id, id.as_uuid())
            .await
            .map_err(sqlx_err)?
            .ok_or(ProjectsError::NotFound)?;
        audit::record(
            &mut tx,
            cx,
            AuditCategory::DomainWrite,
            "projects.resource.unbind",
            row.id,
            json!({"project_id": row.id.to_string(), "resource_id": id.to_string(), "kind": gone.kind}),
        )
        .await?;
        Self::commit(tx).await
    }

    async fn change_currency(
        &self,
        cx: &Ctx,
        project: ProjectId,
        req: ChangeCurrency,
    ) -> Result<Project, ProjectsError> {
        gate(cx, true)?;
        if !currency_ok(&req.currency) {
            return Err(invalid(
                "/currency",
                "invalid_currency",
                "a currency is three capital letters",
            ));
        }
        let mut tx = self.begin(cx).await?;
        let row = Self::manageable(&mut tx, cx, project, true).await?;
        Self::writable(&row)?;
        // The row is held `FOR UPDATE` (changers queue on it). The writers of amounts take the
        // shared side of this advisory lock (PJ6 M6), so one either commits before the guards
        // count (and is counted) or waits for this transaction and then reads the new currency.
        // A module's role has no privilege on this table, so the order is a lock by name.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(wrapt_projects_api::currency_lock_name(row.id))
            .execute(&mut *tx)
            .await
            .map_err(sqlx_err)?;
        if row.currency == req.currency {
            Self::end_read(tx).await?;
            return Ok(row.dto());
        }
        let guards = &self.inner.deps.guards;
        let missing = guards.missing();
        if !missing.is_empty() {
            return Err(ProjectsError::CurrencyGuardsMissing(missing));
        }
        let mut blockers = Vec::new();
        for guard in guards.all() {
            match guard.blocks_change(row.id).await {
                Ok(Some(reason)) => blockers.push(reason),
                Ok(None) => {}
                Err(error) => return Err(internal(&error)),
            }
        }
        if let Some(first) = blockers.first()
            && !req.acknowledge_relabel
        {
            return Err(ProjectsError::CurrencyHasAmounts {
                module: first.module.clone(),
                reason: first.detail.clone(),
            });
        }
        let updated = repo::set_currency(&mut tx, row.id, &req.currency, cx.now())
            .await
            .map_err(sqlx_err)?;
        emit(
            &self.inner.deps.events,
            &mut tx,
            PROJECT_UPDATED,
            row.id,
            Some(updated.version()),
            &ProjectUpdatedV1 {
                project_id: row.id,
                slug: updated.slug.clone(),
                changed: vec!["currency".to_owned()],
            },
        )
        .await?;
        audit::record(
            &mut tx,
            cx,
            AuditCategory::Security,
            "projects.currency.change",
            row.id,
            json!({
                "project_id": row.id.to_string(),
                "from": row.currency,
                "to": req.currency,
                "acknowledge_relabel": req.acknowledge_relabel,
                "blocked_by": blockers.iter().map(|b| b.module.clone()).collect::<Vec<_>>(),
            }),
        )
        .await?;
        Self::commit(tx).await?;
        Ok(updated.dto())
    }

    async fn activate_isolation(&self, cx: &Ctx) -> Result<ActivationReport, ProjectsError> {
        gate(cx, true)?;
        not_narrowed(cx)?;
        if !is_workspace_admin(cx) {
            return Err(ProjectsError::Forbidden);
        }
        let on_before = self.isolation_on();
        if !on_before {
            let not_ready = self.not_ready().await;
            if !not_ready.is_empty() {
                return Err(ProjectsError::IsolationNotReady(not_ready));
            }
            let token = GuardedWrite::for_key(ISOLATION.name()).ok_or(ProjectsError::Internal)?;
            self.inner
                .deps
                .settings
                .write_guarded(cx, token, json!(true))
                .await
                .map_err(|e| match e {
                    SettingsError::Authz(a) => match wrapt_core::HasErrorCode::error_code(&a) {
                        wrapt_core::ErrorCode::StepUpRequired => ProjectsError::StepUpRequired,
                        wrapt_core::ErrorCode::Forbidden => ProjectsError::Forbidden,
                        other => ProjectsError::Platform(other),
                    },
                    other => ProjectsError::Platform(wrapt_core::HasErrorCode::error_code(&other)),
                })?;
        }
        // The setting write is its own transaction, so everything after it is safe to repeat: a
        // crash here leaves isolation on with caches stale for at most their 30 s, and the next
        // call evicts again.
        self.inner.deps.cache.evict_all();
        if !on_before {
            let mut tx = self.begin(cx).await?;
            audit::record(
                &mut tx,
                cx,
                AuditCategory::Security,
                "projects.isolation.activate",
                DEFAULT_PROJECT_ID,
                json!({"setting": ISOLATION.name()}),
            )
            .await?;
            Self::commit(tx).await?;
        }
        Ok(ActivationReport {
            isolation_on: true,
            activated_now: !on_before,
        })
    }
}

impl Projects {
    async fn set_archived(
        &self,
        cx: &Ctx,
        project: ProjectId,
        archived: bool,
    ) -> Result<Project, ProjectsError> {
        gate(cx, true)?;
        if !is_workspace_admin(cx) {
            return Err(ProjectsError::Forbidden);
        }
        let mut tx = self.begin(cx).await?;
        let (row, _) = Self::visible(&mut tx, cx, project, true).await?;
        if !self.isolation_on() {
            // With isolation off the registry holds one project that cannot be taken out of use.
            return Err(ProjectsError::IsolationOff);
        }
        if row.archived() == archived {
            Self::end_read(tx).await?;
            return Ok(row.dto());
        }
        let updated = repo::set_status(&mut tx, row.id, archived, cx.now())
            .await
            .map_err(sqlx_err)?;
        emit(
            &self.inner.deps.events,
            &mut tx,
            PROJECT_ARCHIVED,
            row.id,
            Some(updated.version()),
            &ProjectArchivedV1 {
                project_id: row.id,
                slug: updated.slug.clone(),
                archived,
            },
        )
        .await?;
        audit::record(
            &mut tx,
            cx,
            AuditCategory::DomainWrite,
            if archived {
                "projects.project.archive"
            } else {
                "projects.project.restore"
            },
            row.id,
            json!({"project_id": row.id.to_string()}),
        )
        .await?;
        Self::commit(tx).await?;
        Ok(updated.dto())
    }
}

#[async_trait]
impl ResourceBindings for Projects {
    async fn list(
        &self,
        cx: &Ctx,
        project: ProjectId,
        kind: Option<&str>,
    ) -> Result<Vec<ResourceBinding>, ProjectsError> {
        let mut tx = self.begin(cx).await?;
        let (row, _) = Self::visible(&mut tx, cx, project, false).await?;
        let rows = repo::resources(&mut tx, row.id).await.map_err(sqlx_err)?;
        Self::end_read(tx).await?;
        Ok(rows
            .iter()
            .filter(|r| kind.is_none_or(|k| r.kind == k))
            .map(repo::ResourceRow::dto)
            .collect())
    }

    async fn bind_idempotent(
        &self,
        cx: &Ctx,
        project: ProjectId,
        kind: &str,
        external_id: &str,
        config: serde_json::Value,
    ) -> Result<BindOutcome, ProjectsError> {
        gate(cx, true)?;
        let ext = external_id.trim();
        let existing = |all: Vec<ResourceBinding>| {
            all.into_iter()
                .find(|b| b.kind == kind && b.external_id == ext)
        };
        let all = ResourceBindings::list(self, cx, project, Some(kind)).await?;
        if let Some(b) = existing(all) {
            // A no-op needs no write right: it tells the caller what `list` would.
            return Ok(BindOutcome::AlreadyBound(b));
        }
        let req = NewResource {
            kind: kind.to_owned(),
            external_id: ext.to_owned(),
            connection_id: None,
            label: None,
            config: Some(config),
        };
        match self.bind_resource(cx, project, req).await {
            Ok(b) => Ok(BindOutcome::Bound(b)),
            // Another run bound it between the read and the insert.
            Err(ProjectsError::ResourceExists) => {
                let all = ResourceBindings::list(self, cx, project, Some(kind)).await?;
                existing(all)
                    .map(BindOutcome::AlreadyBound)
                    .ok_or(ProjectsError::ResourceExists)
            }
            Err(e) => Err(e),
        }
    }
}
