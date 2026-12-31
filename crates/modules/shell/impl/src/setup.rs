//! Instance setup (OS6c, ADR-0120 sections 2 and 6): the wizard's step registry, the instance
//! checklist, the two presets and `setup:complete`.
//!
//! The shell cannot depend on Threads or the plugin service (ADR-0002), so the composition root
//! registers what it can answer: a [`SetupStepSource`] per subsystem step (`runner`, `plugins`)
//! and a [`PresetApplier`]. A step is visible only when its source is registered and says it is
//! available; the core steps (`admin`, `instance`, `sign_in`) read identity.
//!
//! Hidden until their subsystem exists, with no code here on purpose:
//!
//! * the **sign-up mode** step (OS6d): a source for the id `sign_up` plus a [`SetupStepDef`] in
//!   [`SOURCED`] is the whole seam; the presets already carry the intended mode (`sign_up`);
//! * agent providers (OS5b), model endpoints (OS5d), mail, sample data (OS6f) and the first
//!   project follow the same way.
//!
//! A step's state is `todo`, `done` or `dismissed` (plan D7). The marker table
//! `shell.instance_step` holds `done` and `dismissed`; no row is `todo`. A source reporting
//! `done` on its own wins over `todo` but never over `dismissed`; a `done` marker does not
//! win over a `todo` source for `runner` and `ai`, which are facts. A required step cannot be
//! dismissed. Every change is one audit event without personal data.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use wrapt_authz::{require_admin, require_step_up};
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_events::audit::{self, AuditCategory, AuditDraft, AuditOutcome};
use wrapt_identity::{IdentityError, InstancePreset, SetupState};
use wrapt_shell_api::ShellError;

use crate::environment::{EnvironmentProbe, EnvironmentView};
use crate::inbox::internal;
use crate::{SCHEMA, ShellDeps};

/// The default instance name.
const DEFAULT_NAME: &str = "Wrapt";

/// Key of the advisory lock that serialises preset application and setup completion.
const SETUP_GUARD_KEY: i64 = 0x0057_5053_4554_5550;

/// What a step is, before any state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetupStepDef {
    /// The stable id (`admin`, `runner`).
    pub id: &'static str,
    /// What the screen calls the step.
    pub title: &'static str,
    /// One line of copy.
    pub description: &'static str,
    /// A required step cannot be dismissed and blocks `setup:complete` until it is done.
    pub required: bool,
    /// The checklist order, ascending.
    pub order: u32,
}

/// The steps identity answers by itself.
pub const CORE: [SetupStepDef; 3] = [
    SetupStepDef {
        id: "admin",
        title: "Create the first admin",
        description: "The person who runs this instance.",
        required: true,
        order: 10,
    },
    SetupStepDef {
        id: "instance",
        title: "Name the instance",
        description: "The name people see, and the address it is served from.",
        required: true,
        order: 20,
    },
    SetupStepDef {
        id: "sign_in",
        title: "Choose how people sign in",
        description: "At least one sign-in method must be on.",
        required: true,
        order: 30,
    },
];

/// The steps a registered [`SetupStepSource`] makes visible.
pub const SOURCED: [SetupStepDef; 4] = [
    SetupStepDef {
        id: "plugins",
        title: "Choose plugins",
        description: "Which modules this instance runs, and which marketplaces it trusts.",
        required: false,
        order: 40,
    },
    SetupStepDef {
        id: "runner",
        title: "Choose a runner",
        description: "Where agent threads run. Until one is chosen as the default, no thread can start.",
        required: false,
        order: 50,
    },
    SetupStepDef {
        id: "ai",
        title: "AI accounts",
        description: "The Claude Code or Codex account threads run on. Until one is connected, no thread can start.",
        required: false,
        order: 55,
    },
    SetupStepDef {
        id: "mail",
        title: "Set up email delivery",
        description: "Outgoing mail for invitations and password resets. Skip it and an admin copies the links by hand.",
        required: false,
        order: 60,
    },
];

/// What a source says about one of its steps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupProbe {
    /// Whether the subsystem exists right now; `false` hides the step.
    pub available: bool,
    /// Whether the subsystem is already in the wanted state.
    pub done: bool,
    /// A line that says why the step is open (or what is set), for the checklist.
    pub detail: Option<String>,
}

/// The composition root's answer for the steps of one subsystem.
#[async_trait]
pub trait SetupStepSource: Send + Sync {
    /// The probe for `step_id`; `None` when the subsystem is absent (the step is hidden).
    async fn probe(&self, cx: &Ctx, step_id: &str) -> Option<SetupProbe>;
}

/// What a preset asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Preset {
    /// `local`, `personal` or `company`.
    pub id: &'static str,
    /// What the screen calls it.
    pub title: &'static str,
    /// One line of copy.
    pub description: &'static str,
    /// The plugins it wants enabled; their requirements follow, core is never touched.
    pub plugins: &'static [&'static str],
    /// The sign-up mode it intends (`closed` or `invite`); OS6d applies it.
    pub sign_up: &'static str,
    /// Whether the host-worktree runner is offered (with an acknowledgement).
    pub host_worktree: bool,
    /// The runner recommendation, in words.
    pub runner_note: &'static str,
    /// The checklist steps it puts first.
    pub emphasis: &'static [&'static str],
}

/// The plugins every preset starts with (ADR-0130 section 2).
const BASIC: &[&str] = &["tasks", "notes", "boards"];

/// The presets, in the order the screen lists them.
pub const PRESETS: [Preset; 3] = [
    Preset {
        id: "local",
        title: "Just me, on this computer",
        description: "One person on their own computer: Tasks, Notes and Boards.",
        plugins: BASIC,
        sign_up: "closed",
        host_worktree: true,
        runner_note: "Run threads on this computer through the host-worktree runner (you acknowledge that it is not isolated).",
        emphasis: &["runner", "ai"],
    },
    Preset {
        id: "personal",
        title: "Just me, on a server",
        description: "One person, from any device: Tasks, Notes and Boards.",
        plugins: BASIC,
        sign_up: "closed",
        host_worktree: true,
        runner_note: "Run threads on your own machine through the host-worktree runner (you acknowledge that it is not isolated), or pick a container runner.",
        emphasis: &["runner"],
    },
    Preset {
        id: "company",
        title: "My team",
        description: "A team: Tasks, Notes and Boards.",
        plugins: BASIC,
        sign_up: "invite",
        host_worktree: false,
        runner_note: "Use an isolated container or Kubernetes runner; the host-worktree runner is not offered.",
        emphasis: &["runner", "plugins"],
    },
];

/// The presets of a server that does not contain the plugins of [`PRESETS`].
pub const CORE_PRESETS: [Preset; 3] = [
    Preset {
        description: "One person on their own computer.",
        plugins: &[],
        ..PRESETS[0]
    },
    Preset {
        description: "One person, from any device.",
        plugins: &[],
        ..PRESETS[1]
    },
    Preset {
        description: "A team.",
        plugins: &[],
        ..PRESETS[2]
    },
];

/// What happened to one plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PluginChange {
    /// It was off and is on now.
    Enabled,
    /// It was on and is off now.
    Disabled,
    /// It already was as the preset wants it.
    Unchanged,
    /// It was left alone; the reason says why.
    Skipped,
}

/// One plugin's outcome in a preset application.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PluginOutcome {
    /// The plugin id.
    pub id: String,
    /// What happened.
    pub outcome: PluginChange,
    /// Why, for a skipped plugin.
    pub reason: Option<String>,
}

/// What applying a preset did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PresetReport {
    /// One entry per plugin the application looked at, in the order it acted.
    pub plugins: Vec<PluginOutcome>,
}

/// Applies a preset's plugin set; the composition root implements it over the plugin service.
#[async_trait]
pub trait PresetApplier: Send + Sync {
    /// Enables and disables plugins so that the enabled set is the preset's closure plus core.
    /// A second call changes nothing.
    ///
    /// # Errors
    /// A refusal of the plugin service for the whole call (not for one plugin).
    async fn apply(&self, cx: &Ctx, preset: &Preset) -> Result<PresetReport, ShellError>;
}

/// The setup sources and the preset applier, registered by the composition root.
#[derive(Clone)]
pub struct SetupRegistry {
    sources: BTreeMap<&'static str, Arc<dyn SetupStepSource>>,
    applier: Option<Arc<dyn PresetApplier>>,
    presets: &'static [Preset],
    environment: Option<Arc<dyn EnvironmentProbe>>,
    name: Arc<dyn Fn() -> String + Send + Sync>,
}

impl Default for SetupRegistry {
    fn default() -> Self {
        Self {
            sources: BTreeMap::new(),
            applier: None,
            presets: &PRESETS,
            environment: None,
            name: Arc::new(|| DEFAULT_NAME.to_owned()),
        }
    }
}

impl std::fmt::Debug for SetupRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SetupRegistry")
            .field("sources", &self.sources.keys().collect::<Vec<_>>())
            .field("applier", &self.applier.is_some())
            .field("environment", &self.environment.is_some())
            .finish_non_exhaustive()
    }
}

impl SetupRegistry {
    /// An empty registry: only the core steps, no preset applier.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers the source of the step `step_id` (one of [`SOURCED`]; any other id is ignored,
    /// because no step by that name exists to show). A second source for the id replaces the
    /// first.
    #[must_use]
    pub fn source(mut self, step_id: &str, source: Arc<dyn SetupStepSource>) -> Self {
        if let Some(def) = SOURCED.iter().find(|d| d.id == step_id) {
            self.sources.insert(def.id, source);
        }
        self
    }

    /// Registers the preset applier.
    #[must_use]
    pub fn applier(mut self, applier: Arc<dyn PresetApplier>) -> Self {
        self.applier = Some(applier);
        self
    }

    /// Offers `presets` instead of [`PRESETS`].
    #[must_use]
    pub fn presets(mut self, presets: &'static [Preset]) -> Self {
        self.presets = presets;
        self
    }

    /// Registers the environment check (OV1 A3); without it the endpoint answers 404.
    #[must_use]
    pub fn environment(mut self, probe: Arc<dyn EnvironmentProbe>) -> Self {
        self.environment = Some(probe);
        self
    }

    /// Tells where the instance name is read from (the settings store).
    #[must_use]
    pub fn instance_name(mut self, name: impl Fn() -> String + Send + Sync + 'static) -> Self {
        self.name = Arc::new(name);
        self
    }
}

/// A step's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SetupStepState {
    /// Still to do.
    Todo,
    /// Done, by an administrator or because the subsystem says so.
    Done,
    /// Skipped on purpose; the checklist keeps showing it as skipped.
    Dismissed,
}

/// One step as the wizard and the checklist show it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct SetupStepView {
    /// The step id.
    pub id: String,
    /// What the screen calls the step.
    pub title: String,
    /// One line of copy.
    pub description: String,
    /// Whether the step is required.
    pub required: bool,
    /// The order, ascending.
    pub order: u32,
    /// The state.
    pub state: SetupStepState,
    /// Why the step is open, or what is set; from the source.
    pub detail: Option<String>,
}

/// The open steps and the counts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ChecklistView {
    /// The steps still `todo`, in order.
    pub items: Vec<SetupStepView>,
    /// Steps still to do.
    pub todo: u32,
    /// Steps done.
    pub done: u32,
    /// Steps dismissed.
    pub dismissed: u32,
}

/// The person who completed setup, as the Instance screen names them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct SetupCompletedBy {
    /// The person's display name.
    pub display_name: String,
}

/// The instance as the setup screens see it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct InstanceView {
    /// The instance name (the setting `system.instance_name`).
    pub name: String,
    /// The public origin in the configuration.
    pub public_origin: String,
    /// The origin the request came from, when it sent one.
    pub request_origin: Option<String>,
    /// Whether `request_origin` equals `public_origin`; `null` without an origin header.
    pub origin_matches: Option<bool>,
    /// `pending` or `complete`.
    pub setup_state: String,
    /// When setup was completed.
    pub completed_at: Option<Timestamp>,
    /// Who completed setup; absent when it is pending, was not recorded, or the person was erased.
    /// The name only, never the id (ADR-0019).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed_by: Option<SetupCompletedBy>,
    /// The preset applied, if any.
    pub preset: Option<String>,
    /// Whether the preset's defaults were applied (once, by `presets/{id}:apply`).
    pub preset_applied: bool,
    /// Whether a first thread can start now, from the actual state (OS6g).
    pub first_thread: FirstThreadView,
    /// Whether the instance is in local mode: the setup was done on this computer, the owner has
    /// no account yet and is the only person (OV1b D6).
    pub local_mode: bool,
    /// Whether the instance is in single-user mode: the
    /// preset is `local` ("Just me, on this computer"), the public origin is a loopback address
    /// and exactly one active person exists. It holds before and after the owner creates an
    /// account, and ends with a move to a server or a second person. Admin then hides Users,
    /// Sign-in and Grants, and the one person holds every data class.
    pub single_user: bool,
}

/// Whether the first agent thread can start, and what is missing. Computed from the state of the
/// subsystems, never from a step marker: an explicit `:complete` on the runner step does not make
/// a thread startable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct FirstThreadView {
    /// True when nothing is missing.
    pub ready: bool,
    /// What is missing: `runner` (no enabled default runner profile) or `provider` (no enabled
    /// AI account bucket with a usable credential).
    pub missing: Vec<String>,
}

/// A preset as the screen lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct PresetView {
    /// `local`, `personal` or `company`.
    pub id: String,
    /// What the screen calls it.
    pub title: String,
    /// One line of copy.
    pub description: String,
    /// The plugins it enables (their requirements follow).
    pub plugins: Vec<String>,
    /// The intended sign-up mode.
    pub sign_up: String,
    /// Whether the host-worktree runner is offered, with an acknowledgement.
    pub host_worktree: bool,
    /// The runner recommendation.
    pub runner_note: String,
    /// The checklist steps it puts first.
    pub emphasis: Vec<String>,
}

impl From<&Preset> for PresetView {
    fn from(p: &Preset) -> Self {
        Self {
            id: p.id.to_owned(),
            title: p.title.to_owned(),
            description: p.description.to_owned(),
            plugins: p.plugins.iter().map(|s| (*s).to_owned()).collect(),
            sign_up: p.sign_up.to_owned(),
            host_worktree: p.host_worktree,
            runner_note: p.runner_note.to_owned(),
            emphasis: p.emphasis.iter().map(|s| (*s).to_owned()).collect(),
        }
    }
}

/// What applying a preset answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct PresetApplied {
    /// The preset applied.
    pub preset: String,
    /// What happened to each plugin.
    pub plugins: Vec<PluginOutcome>,
}

/// Why a setup call failed.
#[derive(Debug, thiserror::Error)]
pub enum SetupError {
    /// A shell-level refusal (not found, conflict) or a storage failure.
    #[error(transparent)]
    Shell(#[from] ShellError),
    /// Identity refused: a stale session, a token, or a failure to read or write the state.
    #[error(transparent)]
    Identity(#[from] IdentityError),
    /// Required steps are still open; their ids.
    #[error("required steps are not done: {0:?}")]
    Incomplete(Vec<String>),
}

/// The instance setup service.
#[derive(Debug, Clone)]
pub struct InstanceSetup {
    deps: ShellDeps,
}

/// Steps whose `done` is what the source says, whatever a `done` marker says.
fn is_fact(id: &str) -> bool {
    matches!(id, "runner" | "ai")
}

fn hidden() -> SetupError {
    SetupError::Shell(ShellError::NotFound)
}

/// Admin only; anyone else is told the wizard does not exist.
fn admin(cx: &Ctx) -> Result<(), SetupError> {
    require_admin(cx.principal()).map_err(|_| hidden())
}

/// Admin with a fresh browser sign-in; a token is refused with `step_up_required`.
fn admin_step_up(cx: &Ctx) -> Result<(), SetupError> {
    admin(cx)?;
    require_step_up(cx.principal(), cx.now()).map_err(|e| SetupError::Identity(e.into()))
}

impl InstanceSetup {
    /// The service over `deps`.
    #[must_use]
    pub const fn new(deps: ShellDeps) -> Self {
        Self { deps }
    }

    /// The instance: name, origins and the setup state.
    ///
    /// # Errors
    /// [`ShellError::NotFound`] for a non-admin, or a read failure.
    pub async fn instance(
        &self,
        cx: &Ctx,
        request_origin: Option<&str>,
    ) -> Result<InstanceView, SetupError> {
        admin(cx)?;
        let identity = &self.deps.identity;
        let instance = identity.instance();
        let public = identity
            .config()
            .public_origin
            .origin()
            .ascii_serialization();
        let request = request_origin
            .map(|o| o.trim().trim_end_matches('/').to_owned())
            .filter(|o| !o.is_empty());
        Ok(InstanceView {
            name: (self.deps.setup.name)(),
            origin_matches: request.as_ref().map(|r| *r == public),
            request_origin: request,
            public_origin: public,
            setup_state: match instance.state().await? {
                SetupState::Pending => "pending",
                SetupState::Complete => "complete",
            }
            .to_owned(),
            completed_at: instance.completed_at().await?,
            completed_by: instance.completed_by().await?.map(|c| SetupCompletedBy {
                display_name: c.display_name,
            }),
            preset: instance.preset().await?.map(|p| p.as_str().to_owned()),
            preset_applied: instance.preset_applied_at().await?.is_some(),
            first_thread: self.first_thread(cx).await,
            local_mode: instance.local_mode().await?.is_some(),
            single_user: instance.single_user().await?.is_some(),
        })
    }

    /// The environment check: what this machine and instance can do. The probe runs for an
    /// administrator only; for anyone else nothing is probed.
    ///
    /// # Errors
    /// [`ShellError::NotFound`] for a non-admin, or when no probe is registered; the identity
    /// error when the people cannot be counted.
    pub async fn environment(
        &self,
        cx: &Ctx,
        request_origin: Option<&str>,
    ) -> Result<EnvironmentView, SetupError> {
        admin(cx)?;
        let probe = self.deps.setup.environment.as_ref().ok_or_else(hidden)?;
        Ok(probe.environment(cx, request_origin).await?)
    }

    /// The readiness of the first thread: an enabled default runner profile and a usable AI
    /// account (each source's own `done`, ignoring any step marker).
    async fn first_thread(&self, cx: &Ctx) -> FirstThreadView {
        let runner = match self.deps.setup.sources.get("runner") {
            Some(source) => source.probe(cx, "runner").await,
            None => None,
        };
        let mut missing = Vec::new();
        if !runner.is_some_and(|p| p.available && p.done) {
            missing.push("runner".to_owned());
        }
        let ai = match self.deps.setup.sources.get("ai") {
            Some(source) => source.probe(cx, "ai").await,
            None => None,
        };
        if !ai.is_some_and(|p| p.available && p.done) {
            missing.push("provider".to_owned());
        }
        FirstThreadView {
            ready: missing.is_empty(),
            missing,
        }
    }

    /// Every visible step with its state, in order.
    ///
    /// # Errors
    /// [`ShellError::NotFound`] for a non-admin, or a read failure.
    pub async fn steps(&self, cx: &Ctx) -> Result<Vec<SetupStepView>, SetupError> {
        admin(cx)?;
        self.views(cx).await
    }

    /// The open steps and the counts.
    ///
    /// # Errors
    /// As [`Self::steps`].
    pub async fn checklist(&self, cx: &Ctx) -> Result<ChecklistView, SetupError> {
        admin(cx)?;
        let all = self.views(cx).await?;
        let count = |s: SetupStepState| {
            u32::try_from(all.iter().filter(|v| v.state == s).count()).unwrap_or(u32::MAX)
        };
        Ok(ChecklistView {
            todo: count(SetupStepState::Todo),
            done: count(SetupStepState::Done),
            dismissed: count(SetupStepState::Dismissed),
            items: all
                .into_iter()
                .filter(|v| v.state == SetupStepState::Todo)
                .collect(),
        })
    }

    /// Marks a step done. Admin with a fresh sign-in.
    ///
    /// # Errors
    /// [`ShellError::NotFound`] for a non-admin or a step that is not visible;
    /// [`IdentityError::Authz`] without a fresh sign-in.
    pub async fn complete_step(&self, cx: &Ctx, id: &str) -> Result<SetupStepView, SetupError> {
        self.mark(cx, id, Some("done")).await
    }

    /// Dismisses a step. A required step is a conflict.
    ///
    /// # Errors
    /// As [`Self::complete_step`], plus [`ShellError::Conflict`] for a required step.
    pub async fn dismiss_step(&self, cx: &Ctx, id: &str) -> Result<SetupStepView, SetupError> {
        self.mark(cx, id, Some("dismissed")).await
    }

    /// Clears the marker: the step is `todo` again (or `done` while its source says so).
    ///
    /// # Errors
    /// As [`Self::complete_step`].
    pub async fn reopen_step(&self, cx: &Ctx, id: &str) -> Result<SetupStepView, SetupError> {
        self.mark(cx, id, None).await
    }

    async fn mark(
        &self,
        cx: &Ctx,
        id: &str,
        state: Option<&'static str>,
    ) -> Result<SetupStepView, SetupError> {
        admin_step_up(cx)?;
        let view = self
            .views(cx)
            .await?
            .into_iter()
            .find(|v| v.id == id)
            .ok_or_else(hidden)?;
        if state == Some("dismissed") && view.required {
            return Err(
                ShellError::Conflict("A required step cannot be dismissed.".to_owned()).into(),
            );
        }
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx)
            .await
            .map_err(internal)?;
        match state {
            Some(state) => {
                sqlx::query(
                    "INSERT INTO shell.instance_step (step_id, state, updated_at) \
                     VALUES ($1, $2, $3) ON CONFLICT (step_id) DO UPDATE SET \
                     state = EXCLUDED.state, updated_at = EXCLUDED.updated_at",
                )
                .bind(&view.id)
                .bind(state)
                .bind(cx.now())
                .execute(&mut *tx)
                .await
                .map_err(internal)?;
            }
            None => {
                sqlx::query("DELETE FROM shell.instance_step WHERE step_id = $1")
                    .bind(&view.id)
                    .execute(&mut *tx)
                    .await
                    .map_err(internal)?;
            }
        }
        let mut draft = AuditDraft::new(
            AuditCategory::Security,
            "shell.instance.step_changed",
            AuditOutcome::Success,
        )
        .details(serde_json::json!({
            "step": view.id,
            "to": state.unwrap_or("todo"),
        }));
        draft.request_id = Some(cx.request_id());
        audit::record(&mut tx, draft).await.map_err(internal)?;
        tx.commit().await.map_err(internal)?;
        self.views(cx)
            .await?
            .into_iter()
            .find(|v| v.id == id)
            .ok_or_else(hidden)
    }

    /// The presets. Admin only.
    ///
    /// # Errors
    /// [`ShellError::NotFound`] for a non-admin.
    pub fn presets(&self, cx: &Ctx) -> Result<Vec<PresetView>, SetupError> {
        admin(cx)?;
        let presets = self.deps.setup.presets.iter();
        Ok(presets.map(PresetView::from).collect())
    }

    /// Applies a preset while setup is pending: enables what it lists and what that requires,
    /// disables the other non-core plugins, records the preset. Applying it again changes
    /// nothing. Admin with a fresh sign-in.
    ///
    /// # Errors
    /// [`ShellError::NotFound`] for a non-admin, an unknown preset, or once setup is complete;
    /// [`IdentityError::Authz`] without a fresh sign-in; [`ShellError::Conflict`] when the
    /// instance has no plugin service.
    pub async fn apply_preset(&self, cx: &Ctx, id: &str) -> Result<PresetApplied, SetupError> {
        admin_step_up(cx)?;
        // One guard for the whole application: a completion waits for it (and the other way
        // round), so plugin changes never land after setup is complete.
        let mut tx = self.guarded(cx).await?;
        let instance = self.deps.identity.instance();
        if instance.state().await? != SetupState::Pending {
            return Err(hidden());
        }
        let mut presets = self.deps.setup.presets.iter();
        let preset = presets.find(|p| p.id == id).ok_or_else(hidden)?;
        let Some(applier) = &self.deps.setup.applier else {
            return Err(
                ShellError::Conflict("This instance cannot manage plugins.".to_owned()).into(),
            );
        };
        let report = applier.apply(cx, preset).await?;
        if let Some(kind) = InstancePreset::parse(preset.id) {
            instance.set_preset(cx, kind).await?;
        }
        // Once: a second application leaves the first stamp.
        instance.mark_preset_applied(cx).await?;
        let count = |c: PluginChange| report.plugins.iter().filter(|p| p.outcome == c).count();
        let mut draft = AuditDraft::new(
            AuditCategory::Security,
            "shell.instance.preset_applied",
            AuditOutcome::Success,
        )
        .details(serde_json::json!({
            "preset": preset.id,
            "enabled": count(PluginChange::Enabled),
            "disabled": count(PluginChange::Disabled),
            "unchanged": count(PluginChange::Unchanged),
            "skipped": count(PluginChange::Skipped),
        }));
        draft.request_id = Some(cx.request_id());
        audit::record(&mut tx, draft).await.map_err(internal)?;
        tx.commit().await.map_err(internal)?;
        Ok(PresetApplied {
            preset: preset.id.to_owned(),
            plugins: report.plugins,
        })
    }

    /// Completes setup (identity burns the setup tokens and records who). Every required step
    /// must be done. Admin with a fresh sign-in.
    ///
    /// # Errors
    /// [`ShellError::NotFound`] for a non-admin or when setup is already complete;
    /// [`IdentityError::Authz`] without a fresh sign-in; [`SetupError::Incomplete`].
    pub async fn complete_setup(&self, cx: &Ctx) -> Result<InstanceView, SetupError> {
        admin_step_up(cx)?;
        let guard = self.guarded(cx).await?;
        let missing: Vec<String> = self
            .views(cx)
            .await?
            .into_iter()
            .filter(|v| v.required && v.state != SetupStepState::Done)
            .map(|v| v.id)
            .collect();
        if !missing.is_empty() {
            return Err(SetupError::Incomplete(missing));
        }
        self.deps.identity.instance().complete_setup(cx).await?;
        guard.commit().await.map_err(internal)?;
        self.instance(cx, None).await
    }

    /// Starts a transaction that holds the setup guard (a Postgres advisory transaction lock
    /// with a key of our own, so it touches no other module's table) until it ends. Preset
    /// application and completion both take it.
    async fn guarded(&self, cx: &Ctx) -> Result<Tx, SetupError> {
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx)
            .await
            .map_err(internal)?;
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(SETUP_GUARD_KEY)
            .execute(&mut *tx)
            .await
            .map_err(internal)?;
        Ok(tx)
    }

    /// Every visible step, in order, with its state.
    async fn views(&self, cx: &Ctx) -> Result<Vec<SetupStepView>, SetupError> {
        let markers = self.markers(cx).await?;
        let identity = &self.deps.identity;
        let has_admin = identity.instance().has_admin().await?;
        // In local mode this computer is the sign-in: no method is enabled and none is needed
        // (OV1b D6).
        let sign_in = identity.instance().local_mode().await?.is_some()
            || identity
                .effective_providers()
                .await?
                .iter()
                .any(|p| p.enabled);
        let mut out = Vec::new();
        for def in CORE.iter().chain(SOURCED.iter()) {
            let (done, detail) = match def.id {
                "admin" => (has_admin, None),
                "instance" => (false, None),
                "sign_in" => (
                    sign_in,
                    (!sign_in).then(|| "No sign-in method is enabled.".to_owned()),
                ),
                id => {
                    let Some(source) = self.deps.setup.sources.get(id) else {
                        continue;
                    };
                    match source.probe(cx, id).await {
                        Some(probe) if probe.available => (probe.done, probe.detail),
                        _ => continue,
                    }
                }
            };
            let state = match markers.get(def.id).map(String::as_str) {
                Some("dismissed") => SetupStepState::Dismissed,
                // Whether a runner or an AI account works is a fact, not a choice: a marker
                // never makes the step done while its source says it is not.
                Some("done") if done || !is_fact(def.id) => SetupStepState::Done,
                _ if done => SetupStepState::Done,
                _ => SetupStepState::Todo,
            };
            out.push(SetupStepView {
                id: def.id.to_owned(),
                title: def.title.to_owned(),
                description: def.description.to_owned(),
                required: def.required,
                order: def.order,
                state,
                detail,
            });
        }
        out.sort_by_key(|v| v.order);
        Ok(out)
    }

    async fn markers(&self, cx: &Ctx) -> Result<BTreeMap<String, String>, SetupError> {
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx)
            .await
            .map_err(internal)?;
        let rows: Vec<(String, String)> =
            sqlx::query_as("SELECT step_id, state FROM shell.instance_step")
                .fetch_all(&mut *tx)
                .await
                .map_err(internal)?;
        tx.rollback().await.map_err(internal)?;
        Ok(rows.into_iter().collect())
    }
}
