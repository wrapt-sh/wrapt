//! The first-run checklist (ADR-0109, ADR-0120 section 8): which steps a person has done, the
//! optional self-reported Granola step, and finishing the checklist.
//!
//! The steps are a registered list ([`steps`]); each has an owner (core, or a module namespace
//! the plugin gate can switch off) and an instance policy: `required`, `optional` or `off`
//! (OS6e; no policy row means `optional`). A required connection step is read from the
//! integrations service as the person sees it (an active user connection of a provider, and for
//! Google the Calendar scope), never ticked. A provider the server has not configured makes its
//! step `unavailable` and not required, so a person is never blocked on something no one can do.
//! A step whose provider is not configured can also be hidden outright (GitHub).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures_core::future::BoxFuture;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use wrapt_authz::{is_system, require_admin, require_step_up};
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::principal::{PrincipalKind, Role};
use wrapt_core::time::Clock;
use wrapt_db::{Db, Tx};
use wrapt_events::audit::{self, AuditCategory, AuditDraft, AuditOutcome};
use wrapt_identity::{IdentityError, OnboardingRequirement, OnboardingState};
use wrapt_integrations_api::IntegrationsError;
use wrapt_integrations_api::dto::{CatalogEntry, Connection, ScopeKind, Status};
use wrapt_plugins_api::ModuleProbe;
use wrapt_shell_api::ShellError;

use crate::inbox::internal;
use crate::{SCHEMA, ShellDeps};

/// The Calendar scope a Google connection must hold (the Google connector's `required_scopes`;
/// the app's tests assert the two agree, since a module does not depend on a connector crate).
pub(crate) const GOOGLE_CALENDAR_SCOPE: &str =
    "https://www.googleapis.com/auth/calendar.events.readonly";

/// The owner of the built-in steps that no module owns.
pub const CORE_OWNER: &str = "core";

/// Who owns a step: the platform, or a module whose namespace the plugin gate can switch off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepOwner {
    /// The platform; always available.
    Core,
    /// A module or plugin namespace such as `meetings`; the step is hidden while it is not
    /// enabled.
    Module(&'static str),
}

impl StepOwner {
    /// The wire name: `core` or the namespace.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Core => CORE_OWNER,
            Self::Module(m) => m,
        }
    }

    fn enabled(self, modules: &dyn ModuleProbe) -> bool {
        match self {
            Self::Core => true,
            Self::Module(m) => modules.enabled(m),
        }
    }
}

/// How a step is satisfied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// An active user connection of `provider`, holding `scope` when one is named. With
    /// `hide_when_unconfigured` the step is left out of the list while the catalog does not
    /// list the provider as configured; otherwise it shows as `unavailable`.
    Connection {
        /// The connector id.
        provider: &'static str,
        /// A scope the connection must hold.
        scope: Option<&'static str>,
        /// Leave the step out when the provider is not configured.
        hide_when_unconfigured: bool,
    },
    /// The person reports it done (`shell.onboarding_tick`).
    SelfReport,
}

/// One registered step.
#[derive(Debug, Clone, Copy)]
pub struct StepDef {
    /// The step id.
    pub id: &'static str,
    /// What the screen calls the step.
    pub title: &'static str,
    /// One line of copy.
    pub description: &'static str,
    /// Who owns it.
    pub owner: StepOwner,
    /// How it is satisfied.
    pub kind: Kind,
    /// An existing instance requires it from the start (the company defaults, ADR-0120 D2): a
    /// `connection` step with this set becomes `required` on the first boot of an instance that
    /// already has people.
    pub required_by_default: bool,
}

/// The static steps, in the order the checklist shows them. Steps that belong to a vendor are
/// not here: they are registered at runtime ([`StepSpec`]).
#[must_use]
pub fn steps() -> &'static [StepDef] {
    const STEPS: &[StepDef] = &[
        StepDef {
            id: "google",
            title: "Connect Google",
            description: "Lets Wrapt read your calendar for meetings.",
            owner: StepOwner::Core,
            kind: Kind::Connection {
                provider: "google",
                scope: Some(GOOGLE_CALENDAR_SCOPE),
                hide_when_unconfigured: false,
            },
            required_by_default: true,
        },
        StepDef {
            id: "granola",
            title: "Share your Granola notes with Wrapt",
            description: "Share your Granola notes with Wrapt, then tick this step.",
            owner: StepOwner::Module("meetings"),
            kind: Kind::SelfReport,
            required_by_default: false,
        },
        StepDef {
            id: "github",
            title: "Connect your GitHub account",
            description: "Links your GitHub account to your work.",
            owner: StepOwner::Core,
            kind: Kind::Connection {
                provider: "github_user",
                scope: None,
                hide_when_unconfigured: true,
            },
            required_by_default: false,
        },
    ];
    STEPS
}

/// How a runtime step is satisfied (a harness `onboarding[]` item).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepSpecKind {
    /// An active user connection of `provider`.
    Connection {
        /// The connector id.
        provider: String,
    },
    /// The person reports it done.
    SelfReport,
}

/// One step a content plugin registers at runtime (PL6, ADR-0115 section 7). The owner is the
/// plugin, `Plugin(<plugin id>)`: the step is shown while the plugin is enabled and its id is
/// `<plugin>.<id>`. A plugin cannot replace a core step: an item whose `id` equals a static step id
/// is dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepSpec {
    /// The plugin id (the owner).
    pub plugin: String,
    /// The item id inside the plugin.
    pub id: String,
    /// What the screen calls the step.
    pub title: String,
    /// One line of copy.
    pub description: String,
    /// How it is satisfied.
    pub kind: StepSpecKind,
    /// The button label of a `connection` step ("Add your key"), when it has its own.
    pub action_label: Option<String>,
    /// A line of help under the step.
    pub hint: Option<String>,
    /// The id of a step that must be settled before this one can be started.
    pub waits_for: Option<String>,
    /// The icon the screen draws for the step (`key`).
    pub icon: Option<String>,
}

/// Where runtime steps come from. The composition root answers from the enabled content plugins;
/// a plugin that is not enabled yields nothing. Called on every checklist read, so it answers
/// from memory.
pub trait StepSource: Send + Sync {
    /// The runtime steps, in order.
    fn dynamic_steps(&self) -> Vec<StepSpec>;

    /// Whether the static step `id` is for a plugin that this server does not contain: nobody is
    /// asked for it and no administrator sees it.
    fn leaves_out(&self, _id: &str) -> bool {
        false
    }
}

/// A source with no runtime steps.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoSteps;

impl StepSource for NoSteps {
    fn dynamic_steps(&self) -> Vec<StepSpec> {
        Vec::new()
    }
}

/// Who owns an [`Entry`].
#[derive(Debug, Clone)]
enum EntryOwner {
    Static(StepOwner),
    Plugin(String),
}

/// How an [`Entry`] is satisfied.
#[derive(Debug, Clone)]
enum EntryKind {
    Connection {
        provider: String,
        scope: Option<String>,
        hide_when_unconfigured: bool,
    },
    SelfReport,
}

/// A static or runtime step, owned: what the checklist works on.
#[derive(Debug, Clone)]
struct Entry {
    id: String,
    title: String,
    description: String,
    owner: EntryOwner,
    kind: EntryKind,
    required_by_default: bool,
    action_label: Option<String>,
    hint: Option<String>,
    waits_for: Option<String>,
    icon: Option<String>,
}

impl Entry {
    fn owner_name(&self) -> String {
        match &self.owner {
            EntryOwner::Static(o) => o.name().to_owned(),
            EntryOwner::Plugin(p) => p.clone(),
        }
    }

    fn enabled(&self, modules: &dyn ModuleProbe) -> bool {
        match &self.owner {
            EntryOwner::Static(o) => o.enabled(modules),
            EntryOwner::Plugin(p) => modules.enabled(p),
        }
    }

    fn view_kind(&self) -> (OnboardingStepKind, Option<String>) {
        match &self.kind {
            EntryKind::Connection { provider, .. } => {
                (OnboardingStepKind::Connection, Some(provider.clone()))
            }
            EntryKind::SelfReport => (OnboardingStepKind::SelfReport, None),
        }
    }
}

impl From<&StepDef> for Entry {
    fn from(def: &StepDef) -> Self {
        Self {
            id: def.id.to_owned(),
            title: def.title.to_owned(),
            description: def.description.to_owned(),
            owner: EntryOwner::Static(def.owner),
            kind: match def.kind {
                Kind::Connection {
                    provider,
                    scope,
                    hide_when_unconfigured,
                } => EntryKind::Connection {
                    provider: provider.to_owned(),
                    scope: scope.map(str::to_owned),
                    hide_when_unconfigured,
                },
                Kind::SelfReport => EntryKind::SelfReport,
            },
            required_by_default: def.required_by_default,
            action_label: None,
            hint: None,
            waits_for: None,
            icon: None,
        }
    }
}

/// The steps in checklist order: the static ones, then the runtime items in source order. A
/// runtime item whose id equals a static step id is dropped (the core wins); a repeated runtime
/// step id keeps the first.
fn entries(source: &dyn StepSource) -> Vec<Entry> {
    let mut out: Vec<Entry> = steps()
        .iter()
        .filter(|d| !source.leaves_out(d.id))
        .map(Entry::from)
        .collect();
    let mut seen: BTreeSet<String> = out.iter().map(|e| e.id.clone()).collect();
    for spec in source.dynamic_steps() {
        let final_id = format!("{}.{}", spec.plugin, spec.id);
        if steps().iter().any(|d| d.id == spec.id) {
            tracing::info!(plugin = %spec.plugin, item = %spec.id, "a plugin onboarding item named like a core step is dropped");
            continue;
        }
        if !seen.insert(final_id.clone()) {
            continue;
        }
        out.push(Entry {
            id: final_id,
            title: spec.title,
            description: spec.description,
            owner: EntryOwner::Plugin(spec.plugin),
            kind: match spec.kind {
                StepSpecKind::Connection { provider } => EntryKind::Connection {
                    provider,
                    scope: None,
                    hide_when_unconfigured: false,
                },
                StepSpecKind::SelfReport => EntryKind::SelfReport,
            },
            required_by_default: false,
            action_label: spec.action_label,
            hint: spec.hint,
            waits_for: spec.waits_for,
            icon: spec.icon,
        });
    }
    out
}

/// The step ids an existing instance requires from the start: the `connection` entries that are
/// required by default, in checklist order.
fn required_by_default(entries: &[Entry]) -> Vec<String> {
    entries
        .iter()
        .filter(|e| e.required_by_default && matches!(e.kind, EntryKind::Connection { .. }))
        .map(|e| e.id.clone())
        .collect()
}

/// What an admin decides about a step for the whole instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum StepPolicy {
    /// Must be done to finish the checklist.
    Required,
    /// Shown, can be skipped. The default.
    Optional,
    /// Not shown and never required.
    Off,
}

impl StepPolicy {
    /// The policy of a step with no row.
    pub const DEFAULT: Self = Self::Optional;

    /// The stored and wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Required => "required",
            Self::Optional => "optional",
            Self::Off => "off",
        }
    }

    pub(crate) fn parse(s: &str) -> Option<Self> {
        match s {
            "required" => Some(Self::Required),
            "optional" => Some(Self::Optional),
            "off" => Some(Self::Off),
            _ => None,
        }
    }
}

/// How a step is satisfied, as the client sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OnboardingStepKind {
    /// Satisfied by an active connection of the step's `provider`.
    Connection,
    /// The person ticks it.
    SelfReport,
}

/// Where the person stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OnboardingStateView {
    /// Gated until the required steps are done.
    Pending,
    /// Finished.
    Done,
    /// Guests have no checklist.
    NotRequired,
}

impl From<OnboardingState> for OnboardingStateView {
    fn from(state: OnboardingState) -> Self {
        match state {
            OnboardingState::Pending => Self::Pending,
            OnboardingState::Done => Self::Done,
            OnboardingState::NotRequired => Self::NotRequired,
        }
    }
}

/// The status of one step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OnboardingStepStatus {
    /// Not done yet.
    Todo,
    /// A working connection exists.
    Connected,
    /// The person's connection exists but needs to be connected again.
    NeedsReconnect,
    /// The self-reported step is done.
    Done,
    /// The server has not configured the provider; the step is not required.
    Unavailable,
}

/// One step of the checklist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct OnboardingStepView {
    /// The step id, such as `google` or `granola`.
    pub id: String,
    /// What the screen calls the step.
    pub title: String,
    /// Whether the step must be done to finish.
    pub required: bool,
    /// Where the step stands.
    pub status: OnboardingStepStatus,
    /// The connected account's name.
    pub account: Option<String>,
    /// The connection the step is judged by.
    #[schema(value_type = Option<String>, format = "uuid")]
    pub connection_id: Option<uuid::Uuid>,
    /// Why a connection needs attention, such as `scope_missing`.
    pub reason: Option<String>,
    /// The instance policy: `required` or `optional` (an `off` step is not listed).
    pub policy: StepPolicy,
    /// The owner: `core` or a module namespace.
    pub owner: String,
    /// One line of copy.
    pub description: Option<String>,
    /// `connection` or `self_report`.
    pub kind: OnboardingStepKind,
    /// The connector id of a `connection` step.
    pub provider: Option<String>,
    /// The catalog name of the `connection` step's provider ("Google"), when the provider is in
    /// the catalog.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_name: Option<String>,
    /// The button label, when the step has its own ("Add your key").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action_label: Option<String>,
    /// A line of help under the step.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    /// The id of a step that must be settled before this one can be started.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waits_for: Option<String>,
    /// The icon the screen draws for the step (`key`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
}

/// The checklist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct OnboardingView {
    /// `pending`, `done` or `not_required`.
    pub state: OnboardingStateView,
    /// Whether finishing the checklist is required of this person.
    pub required: bool,
    /// Whether every required step is connected, so `onboarding:complete` succeeds.
    pub can_complete: bool,
    /// The steps.
    pub steps: Vec<OnboardingStepView>,
}

/// Why a checklist call failed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum OnboardingError {
    /// A shell-level refusal or storage failure.
    #[error(transparent)]
    Shell(#[from] ShellError),
    /// Identity failed to record the completion.
    #[error(transparent)]
    Identity(#[from] IdentityError),
    /// Integrations failed to answer.
    #[error(transparent)]
    Integrations(#[from] IntegrationsError),
    /// Required steps are not done; the ids.
    #[error("required steps are not done: {0:?}")]
    Incomplete(Vec<String>),
    /// Only the self-reported step can be ticked.
    #[error("step `{0}` cannot be ticked")]
    NotTickable(String),
    /// No step has this id.
    #[error("unknown onboarding step `{0}`")]
    UnknownStep(String),
}

/// What integrations says, as the caller sees it.
struct Facts {
    catalog: Vec<CatalogEntry>,
    connections: Vec<Connection>,
}

async fn gather(deps: &ShellDeps, cx: &Ctx) -> Result<Facts, OnboardingError> {
    let catalog = match deps.integrations.catalog(cx).await {
        Ok(catalog) => catalog,
        // Guests and agents see no integrations: every provider step is unavailable.
        Err(IntegrationsError::Forbidden) => Vec::new(),
        Err(error) => return Err(error.into()),
    };
    let connections = match deps.integrations.list_connections(cx).await {
        Ok(connections) => connections,
        Err(IntegrationsError::Forbidden) => Vec::new(),
        Err(error) => return Err(error.into()),
    };
    Ok(Facts {
        catalog,
        connections,
    })
}

async fn ticked(deps: &ShellDeps, cx: &Ctx) -> Result<BTreeSet<String>, ShellError> {
    let user = cx.principal().user_id.as_uuid();
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(internal)?;
    let rows: Vec<String> =
        sqlx::query_scalar("SELECT step_id FROM shell.onboarding_tick WHERE user_id = $1")
            .bind(user)
            .fetch_all(&mut *tx)
            .await
            .map_err(internal)?;
    tx.rollback().await.map_err(internal)?;
    Ok(rows.into_iter().collect())
}

/// The status of a connection step for `user`: the best of their user connections of `provider`.
fn connection_step(
    def: &Entry,
    policy: StepPolicy,
    provider: &str,
    scope: Option<&str>,
    configured: bool,
    user: UserId,
    connections: &[Connection],
) -> OnboardingStepView {
    let mut view = base_view(def, policy);
    view.required = configured && policy == StepPolicy::Required;
    view.status = if configured {
        OnboardingStepStatus::Todo
    } else {
        OnboardingStepStatus::Unavailable
    };
    if !configured {
        return view;
    }
    let own = connections.iter().filter(|c| {
        c.provider == provider
            && c.scope_kind == ScopeKind::User
            && c.owner.as_ref().is_some_and(|o| o.id == user)
    });
    let mut attention: Option<(&Connection, String)> = None;
    for c in own {
        let reason = match c.status {
            Status::Active => {
                if scope.is_none_or(|s| c.granted_scopes.iter().any(|g| g == s)) {
                    view.status = OnboardingStepStatus::Connected;
                    view.account = Some(c.display_name.clone());
                    view.connection_id = Some(c.id.as_uuid());
                    view.reason = None;
                    return view;
                }
                "scope_missing".to_owned()
            }
            Status::NeedsReauth | Status::Expired | Status::Error => c
                .last_error
                .clone()
                .unwrap_or_else(|| "reauth_required".to_owned()),
            // Paused and revoked connections are not a person's to repair here.
            _ => continue,
        };
        if attention.is_none() {
            attention = Some((c, reason));
        }
    }
    if let Some((c, reason)) = attention {
        view.status = OnboardingStepStatus::NeedsReconnect;
        view.account = Some(c.display_name.clone());
        view.connection_id = Some(c.id.as_uuid());
        view.reason = Some(reason);
    }
    view
}

fn base_view(def: &Entry, policy: StepPolicy) -> OnboardingStepView {
    let (kind, provider) = def.view_kind();
    OnboardingStepView {
        id: def.id.clone(),
        title: def.title.clone(),
        required: false,
        status: OnboardingStepStatus::Todo,
        account: None,
        connection_id: None,
        reason: None,
        policy,
        owner: def.owner_name(),
        description: Some(def.description.clone()),
        kind,
        provider,
        provider_name: None,
        action_label: def.action_label.clone(),
        hint: def.hint.clone(),
        waits_for: def.waits_for.clone(),
        icon: def.icon.clone(),
    }
}

/// The policy of each step that has a row; a step with none is [`StepPolicy::DEFAULT`].
type Policies = BTreeMap<String, StepPolicy>;

/// The steps for `user` from what integrations, the ticks, the instance policy and the plugin
/// gate say. A step is left out when its policy is `off`, when its owner is not enabled, or when
/// it hides while its provider is not configured.
fn build_steps_from(
    entries: &[Entry],
    user: UserId,
    catalog: &[CatalogEntry],
    connections: &[Connection],
    ticks: &BTreeSet<String>,
    policies: &Policies,
    modules: &dyn ModuleProbe,
) -> Vec<OnboardingStepView> {
    entries
        .iter()
        .filter_map(|def| {
            let policy = policies
                .get(&def.id)
                .copied()
                .unwrap_or(StepPolicy::DEFAULT);
            if policy == StepPolicy::Off || !def.enabled(modules) {
                return None;
            }
            match &def.kind {
                EntryKind::Connection {
                    provider,
                    scope,
                    hide_when_unconfigured,
                } => {
                    let configured = catalog
                        .iter()
                        .any(|e| e.descriptor.id == *provider && e.configured);
                    if *hide_when_unconfigured && !configured {
                        return None;
                    }
                    let mut view = connection_step(
                        def,
                        policy,
                        provider,
                        scope.as_deref(),
                        configured,
                        user,
                        connections,
                    );
                    view.provider_name = catalog
                        .iter()
                        .find(|e| e.descriptor.id == *provider)
                        .map(|e| e.descriptor.name.clone());
                    Some(view)
                }
                EntryKind::SelfReport => {
                    let mut view = base_view(def, policy);
                    view.required = policy == StepPolicy::Required;
                    if ticks.contains(&def.id) {
                        view.status = OnboardingStepStatus::Done;
                    }
                    Some(view)
                }
            }
        })
        .collect()
}

fn satisfied(step: &OnboardingStepView) -> bool {
    matches!(
        step.status,
        OnboardingStepStatus::Connected | OnboardingStepStatus::Done
    )
}

/// How far a person is through the required steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OnboardingProgress {
    /// Required steps done: connected, or ticked for a self-report step.
    pub done: u8,
    /// Required steps in all: the same list `done` counts from.
    pub total: u8,
    /// A required step that is not done has a connection of the person's that needs to be
    /// reconnected (its status is `needs_reauth`).
    pub attention: bool,
}

/// The progress of `user`: the effective steps (required by policy, owner enabled, provider
/// configured, ticks read) counted the way the checklist counts them.
fn progress_for(
    entries: &[Entry],
    user: UserId,
    catalog: &[CatalogEntry],
    connections: &[Connection],
    ticks: &BTreeSet<String>,
    policies: &Policies,
    modules: &dyn ModuleProbe,
) -> OnboardingProgress {
    let steps = build_steps_from(
        entries,
        user,
        catalog,
        connections,
        ticks,
        policies,
        modules,
    );
    let total = steps.iter().filter(|s| s.required).count();
    let done = steps.iter().filter(|s| s.required && satisfied(s)).count();
    let attention = steps.iter().any(|s| {
        s.required
            && !satisfied(s)
            && s.provider.as_deref().is_some_and(|provider| {
                connections.iter().any(|c| {
                    c.provider == provider
                        && c.scope_kind == ScopeKind::User
                        && c.owner.as_ref().is_some_and(|o| o.id == user)
                        && c.status == Status::NeedsReauth
                })
            })
    });
    OnboardingProgress {
        done: u8::try_from(done).unwrap_or(u8::MAX),
        total: u8::try_from(total).unwrap_or(u8::MAX),
        attention,
    }
}

/// The progress of each of `users` for the Users list (admin): the same evaluation the checklist
/// makes for a person, from the instance policy, the plugin gate, the registered steps, the
/// catalog and connections as the caller read them, and each person's ticks.
///
/// # Errors
/// A storage failure.
pub async fn onboarding_progress(
    db: &Db,
    clock: Arc<dyn Clock>,
    source: &dyn StepSource,
    modules: &dyn ModuleProbe,
    catalog: &[CatalogEntry],
    connections: &[Connection],
    users: &[UserId],
) -> Result<std::collections::HashMap<UserId, OnboardingProgress>, ShellError> {
    let cx = Ctx::system("shell", clock);
    let policies = read_policies(db, &cx).await?;
    let mut tx = Tx::begin(db, SCHEMA, &cx).await.map_err(internal)?;
    let rows: Vec<(uuid::Uuid, String)> = sqlx::query_as(
        "SELECT user_id, step_id FROM shell.onboarding_tick WHERE user_id = ANY($1)",
    )
    .bind(users.iter().map(UserId::as_uuid).collect::<Vec<_>>())
    .fetch_all(&mut *tx)
    .await
    .map_err(internal)?;
    tx.rollback().await.map_err(internal)?;
    let mut ticks: BTreeMap<uuid::Uuid, BTreeSet<String>> = BTreeMap::new();
    for (user, step) in rows {
        ticks.entry(user).or_default().insert(step);
    }
    let all = entries(source);
    let none = BTreeSet::new();
    Ok(users
        .iter()
        .map(|user| {
            let mine = ticks.get(&user.as_uuid()).unwrap_or(&none);
            (
                *user,
                progress_for(&all, *user, catalog, connections, mine, &policies, modules),
            )
        })
        .collect())
}

fn missing(steps: &[OnboardingStepView]) -> Vec<String> {
    steps
        .iter()
        .filter(|s| s.required && !satisfied(s))
        .map(|s| s.id.clone())
        .collect()
}

fn assemble(state: OnboardingState, steps: Vec<OnboardingStepView>) -> OnboardingView {
    OnboardingView {
        state: state.into(),
        required: state != OnboardingState::NotRequired,
        can_complete: missing(&steps).is_empty(),
        steps,
    }
}

fn require_human(cx: &Ctx) -> Result<(), ShellError> {
    let p = cx.principal();
    if p.kind == PrincipalKind::Agent || p.agent.is_some() || p.plugin_id.is_some() || p.is_system()
    {
        return Err(ShellError::Forbidden);
    }
    Ok(())
}

async fn current(
    deps: &ShellDeps,
    cx: &Ctx,
    state: OnboardingState,
) -> Result<OnboardingView, OnboardingError> {
    let facts = gather(deps, cx).await?;
    let ticks = ticked(deps, cx).await?;
    let policies = read_policies(&deps.db, cx).await?;
    let steps = build_steps_from(
        &entries(deps.step_source.as_ref()),
        cx.principal().user_id,
        &facts.catalog,
        &facts.connections,
        &ticks,
        &policies,
        deps.modules.as_ref(),
    );
    Ok(assemble(state, steps))
}

/// The caller's checklist.
///
/// # Errors
/// [`ShellError::Forbidden`] for agents; a storage or integrations failure.
pub(crate) async fn get(deps: &ShellDeps, cx: &Ctx) -> Result<OnboardingView, OnboardingError> {
    require_human(cx)?;
    current(deps, cx, OnboardingState::of(cx.principal())).await
}

/// Finishes the checklist: re-reads the connections, and when every required step is connected
/// lifts the gate. Idempotent for a person who is already done (or a guest).
///
/// # Errors
/// [`OnboardingError::Incomplete`] with the missing step ids; a storage or identity failure.
pub(crate) async fn complete(
    deps: &ShellDeps,
    cx: &Ctx,
) -> Result<OnboardingView, OnboardingError> {
    require_human(cx)?;
    let state = OnboardingState::of(cx.principal());
    if state != OnboardingState::Pending {
        return current(deps, cx, state).await;
    }
    let view = current(deps, cx, state).await?;
    let missing = missing(&view.steps);
    if !missing.is_empty() {
        return Err(OnboardingError::Incomplete(missing));
    }
    deps.identity.mark_onboarded(cx).await?;
    Ok(OnboardingView {
        state: OnboardingStateView::Done,
        ..view
    })
}

/// Records or clears the self-report of the optional step `step`.
///
/// # Errors
/// [`OnboardingError::NotTickable`] for any step but `granola`; a storage failure.
pub(crate) async fn tick(
    deps: &ShellDeps,
    cx: &Ctx,
    step: &str,
    done: bool,
) -> Result<OnboardingView, OnboardingError> {
    require_human(cx)?;
    let all = entries(deps.step_source.as_ref());
    let Some(def) = all
        .iter()
        .find(|d| d.id == step && matches!(d.kind, EntryKind::SelfReport))
        .filter(|d| d.enabled(deps.modules.as_ref()))
    else {
        return Err(OnboardingError::NotTickable(step.to_owned()));
    };
    let user = cx.principal().user_id.as_uuid();
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(internal)?;
    if done {
        sqlx::query(
            "INSERT INTO shell.onboarding_tick (user_id, step_id, ticked_at) VALUES ($1, $2, $3) \
             ON CONFLICT (user_id, step_id) DO NOTHING",
        )
        .bind(user)
        .bind(&def.id)
        .bind(cx.now())
        .execute(&mut *tx)
        .await
        .map_err(internal)?;
    } else {
        sqlx::query("DELETE FROM shell.onboarding_tick WHERE user_id = $1 AND step_id = $2")
            .bind(user)
            .bind(&def.id)
            .execute(&mut *tx)
            .await
            .map_err(internal)?;
    }
    tx.commit().await.map_err(internal)?;
    let state = if cx.principal().role == Role::Guest {
        OnboardingState::NotRequired
    } else {
        OnboardingState::of(cx.principal())
    };
    current(deps, cx, state).await
}

async fn read_policies(db: &Db, cx: &Ctx) -> Result<Policies, ShellError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(internal)?;
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT step_id, policy FROM shell.onboarding_step_policy")
            .fetch_all(&mut *tx)
            .await
            .map_err(internal)?;
    tx.rollback().await.map_err(internal)?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, policy)| StepPolicy::parse(&policy).map(|p| (id, p)))
        .collect())
}

/// One step as an admin sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct OnboardingStepAdminView {
    /// The step id.
    pub id: String,
    /// What the screen calls the step.
    pub title: String,
    /// One line of copy.
    pub description: String,
    /// `core` or the owning module namespace.
    pub owner: String,
    /// Whether the owner is enabled; a step of a disabled owner is hidden from everyone.
    pub available: bool,
    /// The instance policy.
    pub policy: StepPolicy,
    /// The policy a step has until an admin sets one.
    pub default_policy: StepPolicy,
    /// `connection` or `self_report`.
    pub kind: OnboardingStepKind,
    /// The connector id of a `connection` step.
    pub provider: Option<String>,
}

fn admin_view(
    def: &Entry,
    policies: &Policies,
    modules: &dyn ModuleProbe,
) -> OnboardingStepAdminView {
    let (kind, provider) = def.view_kind();
    OnboardingStepAdminView {
        id: def.id.clone(),
        title: def.title.clone(),
        description: def.description.clone(),
        owner: def.owner_name(),
        available: def.enabled(modules),
        policy: policies
            .get(&def.id)
            .copied()
            .unwrap_or(StepPolicy::DEFAULT),
        default_policy: StepPolicy::DEFAULT,
        kind,
        provider,
    }
}

fn authz(error: wrapt_authz::AuthzError) -> OnboardingError {
    OnboardingError::Identity(IdentityError::from(error))
}

/// The registry with each step's policy (admin only).
///
/// # Errors
/// [`OnboardingError::Identity`] for a caller who is not an admin human; a storage failure.
pub(crate) async fn admin_list(
    deps: &ShellDeps,
    cx: &Ctx,
) -> Result<Vec<OnboardingStepAdminView>, OnboardingError> {
    require_admin(cx.principal()).map_err(authz)?;
    let policies = read_policies(&deps.db, cx).await?;
    Ok(entries(deps.step_source.as_ref())
        .iter()
        .map(|d| admin_view(d, &policies, deps.modules.as_ref()))
        .collect())
}

/// Sets the policy of step `id` (admin only, fresh browser authentication), with one audit event
/// in the same transaction. Writing the current policy again changes nothing and records nothing.
///
/// # Errors
/// [`OnboardingError::Identity`] for a stale session, a token or a non-admin;
/// [`OnboardingError::UnknownStep`]; a storage failure.
pub(crate) async fn set_policy(
    deps: &ShellDeps,
    cx: &Ctx,
    id: &str,
    policy: StepPolicy,
) -> Result<OnboardingStepAdminView, OnboardingError> {
    require_admin(cx.principal()).map_err(authz)?;
    if !is_system(cx.principal()) {
        require_step_up(cx.principal(), cx.now()).map_err(authz)?;
    }
    let all = entries(deps.step_source.as_ref());
    let def = all
        .iter()
        .find(|d| d.id == id)
        .ok_or_else(|| OnboardingError::UnknownStep(id.to_owned()))?;
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(internal)?;
    // Materialise an absent row as the default first, so the lock below always has a row to
    // serialise on: two concurrent first writes would otherwise both read "absent" and one
    // audit event could be lost.
    sqlx::query(
        "INSERT INTO shell.onboarding_step_policy (step_id, policy, updated_at) \
         VALUES ($1, $2, $3) ON CONFLICT (step_id) DO NOTHING",
    )
    .bind(&def.id)
    .bind(StepPolicy::DEFAULT.as_str())
    .bind(cx.now())
    .execute(&mut *tx)
    .await
    .map_err(internal)?;
    let old: String = sqlx::query_scalar(
        "SELECT policy FROM shell.onboarding_step_policy WHERE step_id = $1 FOR UPDATE",
    )
    .bind(&def.id)
    .fetch_one(&mut *tx)
    .await
    .map_err(internal)?;
    let old_policy = StepPolicy::parse(&old).unwrap_or(StepPolicy::DEFAULT);
    if old_policy != policy {
        sqlx::query(
            "INSERT INTO shell.onboarding_step_policy (step_id, policy, updated_at) \
             VALUES ($1, $2, $3) \
             ON CONFLICT (step_id) DO UPDATE SET policy = EXCLUDED.policy, \
             updated_at = EXCLUDED.updated_at",
        )
        .bind(&def.id)
        .bind(policy.as_str())
        .bind(cx.now())
        .execute(&mut *tx)
        .await
        .map_err(internal)?;
    }
    if old_policy != policy {
        let mut draft = AuditDraft::new(
            AuditCategory::Security,
            "shell.onboarding.step_policy_changed",
            AuditOutcome::Success,
        )
        .details(serde_json::json!({
            "step": def.id,
            "old": old_policy.as_str(),
            "new": policy.as_str(),
        }));
        draft.request_id = Some(cx.request_id());
        audit::record(&mut tx, draft).await.map_err(internal)?;
    }
    tx.commit().await.map_err(internal)?;
    let policies = BTreeMap::from([(def.id.clone(), policy)]);
    Ok(admin_view(def, &policies, deps.modules.as_ref()))
}

/// Answers identity's question "is any first-run step required" from the policy table and the
/// plugin gate (OS6e). A step counts when its policy is `required` and its owner is enabled; the
/// provider's configuration needs a person's context and is not consulted.
struct Requirement {
    db: Db,
    clock: Arc<dyn Clock>,
    modules: Arc<dyn ModuleProbe>,
    source: Arc<dyn StepSource>,
}

impl OnboardingRequirement for Requirement {
    fn any_required(&self) -> BoxFuture<'_, Result<bool, IdentityError>> {
        Box::pin(async move {
            let cx = Ctx::system("shell", self.clock.clone());
            let policies = read_policies(&self.db, &cx).await.map_err(|error| {
                tracing::warn!(%error, "the onboarding policy could not be read");
                IdentityError::Internal("the onboarding policy could not be read")
            })?;
            Ok(entries(self.source.as_ref()).iter().any(|d| {
                policies.get(&d.id) == Some(&StepPolicy::Required)
                    && d.enabled(self.modules.as_ref())
            }))
        })
    }
}

/// The hook the composition root binds with `Identity::set_onboarding_requirement`.
#[must_use]
pub fn onboarding_requirement(deps: &ShellDeps) -> Arc<dyn OnboardingRequirement> {
    Arc::new(Requirement {
        db: deps.db.clone(),
        clock: deps.clock.clone(),
        modules: deps.modules.clone(),
        source: deps.step_source.clone(),
    })
}

/// The company defaults (D2): on the first call ever, and only when the instance already has a
/// person besides the system user, every registered connection step that is required by default
/// (`google`) becomes `required`, so an existing
/// instance behaves as it did before policies existed. A fresh instance stays all-optional.
/// Idempotent and safe to call from concurrent starts: the marker row is inserted once, and only
/// the call that inserted it may write. Returns whether this call wrote the defaults.
///
/// # Errors
/// A storage failure.
pub async fn backfill_onboarding_policy(
    db: &Db,
    clock: Arc<dyn Clock>,
    has_people: bool,
) -> Result<bool, ShellError> {
    let cx = Ctx::system("shell", clock);
    let mut tx = Tx::begin(db, SCHEMA, &cx).await.map_err(internal)?;
    let inserted: Option<bool> = sqlx::query_scalar(
        "INSERT INTO shell.onboarding_policy_init (initialised_at) VALUES ($1) \
         ON CONFLICT (one) DO NOTHING RETURNING one",
    )
    .bind(cx.now())
    .fetch_optional(&mut *tx)
    .await
    .map_err(internal)?;
    let wrote = inserted.is_some() && has_people;
    if wrote {
        for step in required_by_default(&entries(&NoSteps)) {
            sqlx::query(
                "INSERT INTO shell.onboarding_step_policy (step_id, policy, updated_at) \
                 VALUES ($1, 'required', $2) ON CONFLICT (step_id) DO NOTHING",
            )
            .bind(&step)
            .bind(cx.now())
            .execute(&mut *tx)
            .await
            .map_err(internal)?;
        }
    }
    tx.commit().await.map_err(internal)?;
    Ok(wrote)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;
    use uuid::Uuid;
    use wrapt_integrations_api::dto::{AuthMode, Descriptor};

    fn me() -> UserId {
        UserId::from_uuid(Uuid::from_u128(1))
    }

    fn entry(id: &str, configured: bool) -> CatalogEntry {
        CatalogEntry {
            descriptor: Descriptor {
                id: id.to_owned(),
                name: id.to_owned(),
                auth_mode: AuthMode::Oauth2,
                scope_kinds: vec![ScopeKind::User],
                config_schema: json!({}),
                secret_names: vec![],
                required_secrets: vec![],
                streams: vec![],
                max_body_bytes: 0,
                mark: None,
                logo: None,
            },
            configured,
        }
    }

    fn conn(provider: &str, owner: UserId, status: &str, scopes: &[&str]) -> Connection {
        serde_json::from_value(json!({
            "id": Uuid::now_v7(), "provider": provider, "provider_name": provider,
            "scope_kind": "user", "owner": {"id": owner, "name": "Fictional Person"},
            "external_account_id": "acct", "display_name": "person@wrapt.example",
            "granted_scopes": scopes, "status": status, "status_detail": null,
            "last_error": null, "config": {}, "configured_by_environment": false,
            "streams": [], "webhook_path": null,
            "created_at": "2026-11-02T10:00:00Z", "updated_at": "2026-11-02T10:00:00Z"
        }))
        .unwrap()
    }

    fn catalog(google: bool, acme: bool) -> Vec<CatalogEntry> {
        vec![entry("google", google), entry("acme", acme)]
    }

    /// The company policy: Google and the Acme key required, the rest optional.
    fn company() -> Policies {
        pol(&[
            ("google", StepPolicy::Required),
            ("acme-harness.key", StepPolicy::Required),
        ])
    }

    fn pol(rows: &[(&str, StepPolicy)]) -> Policies {
        rows.iter().map(|(id, p)| ((*id).to_owned(), *p)).collect()
    }

    /// A probe with Meetings switched off.
    struct Off(&'static str);
    impl ModuleProbe for Off {
        fn enabled(&self, module_id: &str) -> bool {
            module_id != self.0
        }
    }

    fn steps(
        catalog: &[CatalogEntry],
        connections: &[Connection],
        ticks: &[&str],
    ) -> Vec<OnboardingStepView> {
        steps_with(
            catalog,
            connections,
            ticks,
            &company(),
            &wrapt_plugins_api::AlwaysOn,
        )
    }

    fn steps_with(
        catalog: &[CatalogEntry],
        connections: &[Connection],
        ticks: &[&str],
        policies: &Policies,
        modules: &dyn ModuleProbe,
    ) -> Vec<OnboardingStepView> {
        let ticks = ticks.iter().map(|s| (*s).to_owned()).collect();
        build_steps(me(), catalog, connections, &ticks, policies, modules)
    }

    fn ids(list: &[OnboardingStepView]) -> Vec<&str> {
        list.iter().map(|s| s.id.as_str()).collect()
    }

    #[test]
    fn the_static_steps_come_first_and_the_plugin_items_after_them_namespaced() {
        let ids: Vec<_> = super::steps().iter().map(|s| s.id).collect();
        assert_eq!(ids, ["google", "granola", "github"]);
        let all = entries(&harness_like());
        let found: Vec<_> = all.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(found, ["google", "granola", "github", "acme-harness.key"]);
        let owners: Vec<_> = all.iter().map(Entry::owner_name).collect();
        assert_eq!(owners, ["core", "meetings", "core", "acme-harness"]);
        let none: Vec<_> = entries(&NoSteps).iter().map(|e| e.id.clone()).collect();
        assert_eq!(none, ["google", "granola", "github"]);
    }

    #[test]
    fn a_static_step_of_a_plugin_that_is_not_on_the_server_is_no_step_at_all() {
        struct NoMeetings;
        impl StepSource for NoMeetings {
            fn dynamic_steps(&self) -> Vec<StepSpec> {
                Vec::new()
            }
            fn leaves_out(&self, id: &str) -> bool {
                ["google", "granola"].contains(&id)
            }
        }
        let left: Vec<_> = entries(&NoMeetings).iter().map(|e| e.id.clone()).collect();
        assert_eq!(left, ["github"]);
        assert!(required_by_default(&entries(&NoMeetings)).is_empty());
    }

    #[test]
    fn the_company_defaults_are_the_connection_items_required_by_default() {
        assert_eq!(required_by_default(&entries(&NoSteps)), ["google"]);
        // A plugin's item is never a company default.
        assert_eq!(required_by_default(&entries(&harness_like())), ["google"]);
    }

    #[test]
    fn the_progress_counts_required_steps_including_self_report_ticks() {
        let required = pol(&[
            ("google", StepPolicy::Required),
            ("acme-harness.key", StepPolicy::Required),
            ("granola", StepPolicy::Required),
        ]);
        let on = &wrapt_plugins_api::AlwaysOn;
        let all = catalog(true, true);
        let go = |connections: &[Connection], ticks: &[&str], policies: &Policies| {
            let ticks = ticks.iter().map(|s| (*s).to_owned()).collect();
            progress_for(
                &entries(&harness_like()),
                me(),
                &all,
                connections,
                &ticks,
                policies,
                on,
            )
        };
        let google = conn("google", me(), "active", &[GOOGLE_CALENDAR_SCOPE]);
        // A required self-report step counts only once ticked.
        assert_eq!(
            go(std::slice::from_ref(&google), &[], &required),
            OnboardingProgress {
                done: 1,
                total: 3,
                attention: false
            }
        );
        assert_eq!(
            go(std::slice::from_ref(&google), &["granola"], &required),
            OnboardingProgress {
                done: 2,
                total: 3,
                attention: false
            }
        );
        // A connection that needs reauth is attention, not done.
        let stale = conn("acme", me(), "needs_reauth", &[]);
        assert_eq!(
            go(&[google, stale], &[], &required),
            OnboardingProgress {
                done: 1,
                total: 3,
                attention: true
            }
        );
        // With every policy optional nothing is required, so nothing counts.
        assert_eq!(
            go(&[], &["granola"], &Policies::new()),
            OnboardingProgress {
                done: 0,
                total: 0,
                attention: false
            }
        );
    }

    #[test]
    fn a_fresh_instance_has_every_step_optional_and_nothing_required() {
        let list = steps_with(
            &with_github(true),
            &[],
            &[],
            &Policies::new(),
            &wrapt_plugins_api::AlwaysOn,
        );
        assert_eq!(
            ids(&list),
            ["google", "granola", "github", "acme-harness.key"]
        );
        assert!(
            list.iter()
                .all(|s| !s.required && s.policy == StepPolicy::Optional)
        );
        assert!(missing(&list).is_empty());
        assert!(assemble(OnboardingState::Pending, list).can_complete);
    }

    #[test]
    fn off_hides_the_step_and_it_is_never_required() {
        let policies = pol(&[
            ("google", StepPolicy::Off),
            ("acme-harness.key", StepPolicy::Required),
        ]);
        let list = steps_with(
            &catalog(true, true),
            &[],
            &[],
            &policies,
            &wrapt_plugins_api::AlwaysOn,
        );
        assert_eq!(ids(&list), ["granola", "acme-harness.key"]);
        assert_eq!(missing(&list), ["acme-harness.key"]);
    }

    #[test]
    fn optional_shows_with_required_false_and_required_is_required() {
        let policies = pol(&[("acme-harness.key", StepPolicy::Required)]);
        let list = steps_with(
            &catalog(true, true),
            &[],
            &[],
            &policies,
            &wrapt_plugins_api::AlwaysOn,
        );
        assert!(!list[0].required);
        assert_eq!(list[0].policy, StepPolicy::Optional);
        assert!(list[2].required);
        assert_eq!(list[2].policy, StepPolicy::Required);
        assert_eq!(missing(&list), ["acme-harness.key"]);
    }

    #[test]
    fn a_required_self_report_blocks_until_ticked() {
        let policies = pol(&[("granola", StepPolicy::Required)]);
        let blocked = steps_with(
            &catalog(true, true),
            &[],
            &[],
            &policies,
            &wrapt_plugins_api::AlwaysOn,
        );
        assert_eq!(missing(&blocked), ["granola"]);
        assert!(!assemble(OnboardingState::Pending, blocked).can_complete);
        let ticked = steps_with(
            &catalog(true, true),
            &[],
            &["granola"],
            &policies,
            &wrapt_plugins_api::AlwaysOn,
        );
        assert!(missing(&ticked).is_empty());
        assert!(assemble(OnboardingState::Pending, ticked).can_complete);
    }

    #[test]
    fn a_step_of_a_disabled_module_is_hidden_whatever_its_policy() {
        let policies = pol(&[("granola", StepPolicy::Required)]);
        let off = steps_with(&catalog(true, true), &[], &[], &policies, &Off("meetings"));
        assert!(!ids(&off).contains(&"granola"));
        assert!(missing(&off).is_empty());
        let on = steps_with(
            &catalog(true, true),
            &[],
            &[],
            &policies,
            &wrapt_plugins_api::AlwaysOn,
        );
        assert!(ids(&on).contains(&"granola"));
        // An unrelated module being off changes nothing.
        let other = steps_with(&catalog(true, true), &[], &[], &policies, &Off("tasks"));
        assert!(ids(&other).contains(&"granola"));
    }

    #[test]
    fn a_required_step_with_an_unconfigured_provider_stays_unavailable_and_not_required() {
        let list = steps(&catalog(false, true), &[], &[]);
        assert_eq!(list[0].status, OnboardingStepStatus::Unavailable);
        assert_eq!(list[0].policy, StepPolicy::Required);
        assert!(!list[0].required);
    }

    #[test]
    fn the_view_carries_owner_description_kind_and_provider() {
        let list = steps(&with_github(true), &[], &[]);
        assert_eq!(list[0].owner, "core");
        assert_eq!(list[0].kind, OnboardingStepKind::Connection);
        assert_eq!(list[0].provider.as_deref(), Some("google"));
        assert!(list[0].description.is_some());
        assert_eq!(list[1].owner, "meetings");
        assert_eq!(list[1].kind, OnboardingStepKind::SelfReport);
        assert_eq!(list[1].provider, None);
        assert_eq!(list[2].provider.as_deref(), Some("github_user"));
    }

    #[test]
    fn a_step_with_registry_fields_lists_them_and_core_steps_list_none() {
        let list = build_steps(
            me(),
            &catalog(true, true),
            &[],
            &BTreeSet::new(),
            &Policies::new(),
            &wrapt_plugins_api::AlwaysOn,
        );
        let acme = list.iter().find(|s| s.id == "acme-harness.key").unwrap();
        assert_eq!(acme.action_label.as_deref(), Some("Add your Acme key"));
        assert_eq!(
            acme.hint.as_deref(),
            Some("You enter the base URL and a token.")
        );
        assert_eq!(acme.waits_for.as_deref(), Some("google"));
        assert_eq!(acme.icon.as_deref(), Some("key"));
        for core in list.iter().filter(|s| s.id != "acme-harness.key") {
            assert_eq!(
                (&core.action_label, &core.hint, &core.waits_for, &core.icon),
                (&None, &None, &None, &None),
                "{}",
                core.id
            );
        }
        // Absent fields are left out of the JSON.
        let json = serde_json::to_value(&list[0]).unwrap();
        for key in ["action_label", "hint", "waits_for", "icon"] {
            assert!(json.get(key).is_none(), "{key}");
        }
    }

    #[test]
    fn provider_name_is_the_catalog_name_of_a_connection_step() {
        let mut cat = catalog(true, true);
        cat.iter_mut()
            .find(|e| e.descriptor.id == "google")
            .unwrap()
            .descriptor
            .name = "Google Workspace".to_owned();
        let list = build_steps(
            me(),
            &cat,
            &[],
            &BTreeSet::new(),
            &Policies::new(),
            &wrapt_plugins_api::AlwaysOn,
        );
        let google = list.iter().find(|s| s.id == "google").unwrap();
        assert_eq!(google.provider_name.as_deref(), Some("Google Workspace"));
        let acme = list.iter().find(|s| s.id == "acme-harness.key").unwrap();
        assert_eq!(acme.provider_name.as_deref(), Some("acme"));
        let granola = list.iter().find(|s| s.id == "granola").unwrap();
        assert_eq!(
            granola.provider_name, None,
            "a self-report step has no provider"
        );
        // A provider that is not in the catalog has no name.
        let list = build_steps(
            me(),
            &[],
            &[],
            &BTreeSet::new(),
            &Policies::new(),
            &wrapt_plugins_api::AlwaysOn,
        );
        assert!(list.iter().all(|s| s.provider_name.is_none()));
    }

    fn with_github(configured: bool) -> Vec<CatalogEntry> {
        let mut c = catalog(true, true);
        c.push(entry("github_user", configured));
        c
    }

    #[test]
    fn the_github_step_is_absent_when_the_provider_is_not_configured() {
        let ids =
            |list: &[OnboardingStepView]| list.iter().map(|s| s.id.clone()).collect::<Vec<_>>();
        assert_eq!(
            ids(&steps(&with_github(false), &[], &[])),
            ["google", "granola", "acme-harness.key"]
        );
        // A catalog that does not list it at all (guests, agents) gives none either.
        assert!(steps(&[], &[], &[]).iter().all(|s| s.id != "github"));
    }

    #[test]
    fn the_github_step_is_todo_when_configured_and_never_required() {
        let list = steps(&with_github(true), &[], &[]);
        assert_eq!(list[2].id, "github");
        assert_eq!(list[2].title, "Connect your GitHub account");
        assert_eq!(list[2].status, OnboardingStepStatus::Todo);
        assert!(!list[2].required);
        assert_eq!(missing(&list), ["google", "acme-harness.key"]);
        // Nothing else needed: finishing is possible without it.
        let done = steps(
            &with_github(true),
            &[
                conn("google", me(), "active", &[GOOGLE_CALENDAR_SCOPE]),
                conn("acme", me(), "active", &[]),
            ],
            &[],
        );
        assert!(missing(&done).is_empty());
        assert!(assemble(OnboardingState::Pending, done).can_complete);
    }

    #[test]
    fn the_github_step_shows_the_own_connection_and_ignores_others() {
        let other = UserId::from_uuid(Uuid::from_u128(2));
        let list = steps(
            &with_github(true),
            &[conn("github_user", other, "active", &[])],
            &[],
        );
        assert_eq!(list[2].status, OnboardingStepStatus::Todo);
        let list = steps(
            &with_github(true),
            &[conn("github_user", me(), "active", &[])],
            &[],
        );
        assert_eq!(list[2].status, OnboardingStepStatus::Connected);
        assert_eq!(list[2].account.as_deref(), Some("person@wrapt.example"));
        assert!(list[2].connection_id.is_some());
        assert!(!list[2].required);
        let list = steps(
            &with_github(true),
            &[conn("github_user", me(), "needs_reauth", &[])],
            &[],
        );
        assert_eq!(list[2].status, OnboardingStepStatus::NeedsReconnect);
        assert!(!list[2].required);
    }

    #[test]
    fn nothing_connected_is_todo_and_blocks_completion() {
        let list = steps(&catalog(true, true), &[], &[]);
        assert_eq!(list[0].status, OnboardingStepStatus::Todo);
        assert_eq!(list[2].status, OnboardingStepStatus::Todo);
        assert!(list[0].required && !list[1].required && list[2].required);
        assert_eq!(missing(&list), ["google", "acme-harness.key"]);
        assert!(!assemble(OnboardingState::Pending, list).can_complete);
    }

    #[test]
    fn google_needs_the_calendar_scope() {
        let no_scope = [conn("google", me(), "active", &["openid"])];
        let list = steps(&catalog(true, true), &no_scope, &[]);
        assert_eq!(list[0].status, OnboardingStepStatus::NeedsReconnect);
        assert_eq!(list[0].reason.as_deref(), Some("scope_missing"));
        assert_eq!(list[0].account.as_deref(), Some("person@wrapt.example"));
        let ok = [conn("google", me(), "active", &[GOOGLE_CALENDAR_SCOPE])];
        let list = steps(&catalog(true, true), &ok, &[]);
        assert_eq!(list[0].status, OnboardingStepStatus::Connected);
        assert!(list[0].connection_id.is_some());
    }

    #[test]
    fn a_connection_that_needs_reauth_needs_reconnect() {
        let list = steps(
            &catalog(true, true),
            &[conn("acme", me(), "needs_reauth", &[])],
            &[],
        );
        assert_eq!(list[2].status, OnboardingStepStatus::NeedsReconnect);
        assert_eq!(list[2].reason.as_deref(), Some("reauth_required"));
        // Another working connection of the same provider wins.
        let list = steps(
            &catalog(true, true),
            &[
                conn("acme", me(), "needs_reauth", &[]),
                conn("acme", me(), "active", &[]),
            ],
            &[],
        );
        assert_eq!(list[2].status, OnboardingStepStatus::Connected);
        assert_eq!(list[2].reason, None);
    }

    #[test]
    fn someone_elses_and_revoked_connections_do_not_count() {
        let other = UserId::from_uuid(Uuid::from_u128(2));
        let list = steps(
            &catalog(true, true),
            &[
                conn("acme", other, "active", &[]),
                conn("acme", me(), "revoked", &[]),
            ],
            &[],
        );
        assert_eq!(list[2].status, OnboardingStepStatus::Todo);
    }

    #[test]
    fn an_unconfigured_provider_is_unavailable_and_not_required() {
        let list = steps(&catalog(false, true), &[], &[]);
        assert_eq!(list[0].status, OnboardingStepStatus::Unavailable);
        assert!(!list[0].required);
        assert_eq!(missing(&list), ["acme-harness.key"]);
        let all_off = steps(&[], &[], &[]);
        assert!(missing(&all_off).is_empty());
        assert!(assemble(OnboardingState::Pending, all_off).can_complete);
    }

    #[test]
    fn granola_is_done_when_ticked_and_never_required() {
        let list = steps(&catalog(true, true), &[], &["granola"]);
        assert_eq!(list[1].status, OnboardingStepStatus::Done);
        assert!(!list[1].required);
        assert!(!missing(&list).contains(&"granola".to_owned()));
    }

    #[test]
    fn guests_are_not_required() {
        let view = assemble(OnboardingState::NotRequired, steps(&[], &[], &[]));
        assert!(!view.required);
        assert_eq!(view.state, OnboardingStateView::NotRequired);
    }

    // ---- runtime steps (PL6, T5) ----

    struct Fixed(Vec<StepSpec>);
    impl StepSource for Fixed {
        fn dynamic_steps(&self) -> Vec<StepSpec> {
            self.0.clone()
        }
    }

    fn spec(plugin: &str, id: &str, kind: StepSpecKind) -> StepSpec {
        StepSpec {
            plugin: plugin.to_owned(),
            id: id.to_owned(),
            title: format!("Step {id}"),
            description: "Fictional copy.".to_owned(),
            kind,
            action_label: None,
            hint: None,
            waits_for: None,
            icon: None,
        }
    }

    /// The onboarding item of an installed harness as the composition root delivers it.
    fn harness_spec() -> StepSpec {
        StepSpec {
            plugin: "acme-harness".to_owned(),
            id: "key".to_owned(),
            title: "Connect Acme".to_owned(),
            description: "Your agent threads use this key to read and write Acme as you."
                .to_owned(),
            kind: StepSpecKind::Connection {
                provider: "acme".to_owned(),
            },
            action_label: Some("Add your Acme key".to_owned()),
            hint: Some("You enter the base URL and a token.".to_owned()),
            waits_for: Some("google".to_owned()),
            icon: Some("key".to_owned()),
        }
    }

    fn harness_like() -> Fixed {
        Fixed(vec![harness_spec()])
    }

    /// The tests' step list: the static steps plus an installed harness's item.
    fn build_steps(
        user: UserId,
        catalog: &[CatalogEntry],
        connections: &[Connection],
        ticks: &BTreeSet<String>,
        policies: &Policies,
        modules: &dyn ModuleProbe,
    ) -> Vec<OnboardingStepView> {
        build_steps_from(
            &entries(&harness_like()),
            user,
            catalog,
            connections,
            ticks,
            policies,
            modules,
        )
    }

    fn with_source(
        source: &dyn StepSource,
        catalog: &[CatalogEntry],
        ticks: &[&str],
        policies: &Policies,
        modules: &dyn ModuleProbe,
    ) -> Vec<OnboardingStepView> {
        let ticks = ticks.iter().map(|s| (*s).to_owned()).collect();
        build_steps_from(
            &entries(source),
            me(),
            catalog,
            &[],
            &ticks,
            policies,
            modules,
        )
    }

    #[test]
    fn a_runtime_step_appears_after_the_static_list_owned_by_its_plugin() {
        let source = Fixed(vec![
            harness_spec(),
            spec(
                "acme-harness",
                "crm",
                StepSpecKind::Connection {
                    provider: "crm_x".to_owned(),
                },
            ),
            spec("acme-harness", "intro", StepSpecKind::SelfReport),
        ]);
        let mut cat = with_github(true);
        cat.push(entry("crm_x", true));
        let list = with_source(
            &source,
            &cat,
            &[],
            &Policies::new(),
            &wrapt_plugins_api::AlwaysOn,
        );
        assert_eq!(
            ids(&list),
            [
                "google",
                "granola",
                "github",
                "acme-harness.key",
                "acme-harness.crm",
                "acme-harness.intro"
            ]
        );
        let crm = &list[4];
        assert_eq!(crm.owner, "acme-harness");
        assert_eq!(crm.kind, OnboardingStepKind::Connection);
        assert_eq!(crm.provider.as_deref(), Some("crm_x"));
        assert_eq!(crm.policy, StepPolicy::Optional);
        assert!(!crm.required);
        assert_eq!(list[5].kind, OnboardingStepKind::SelfReport);
        assert_eq!(list[5].provider, None);
    }

    #[test]
    fn a_runtime_step_is_hidden_while_its_plugin_is_not_enabled() {
        let source = Fixed(vec![spec(
            "acme-harness",
            "intro",
            StepSpecKind::SelfReport,
        )]);
        let off = with_source(
            &source,
            &catalog(true, true),
            &[],
            &Policies::new(),
            &Off("acme-harness"),
        );
        assert!(!ids(&off).contains(&"acme-harness.intro"));
        // Removing the item from the source drops it too.
        let gone = with_source(
            &harness_like(),
            &catalog(true, true),
            &[],
            &Policies::new(),
            &wrapt_plugins_api::AlwaysOn,
        );
        assert_eq!(ids(&gone), ["google", "granola", "acme-harness.key"]);
    }

    #[test]
    fn a_runtime_step_takes_the_admin_policy() {
        let source = Fixed(vec![spec(
            "acme-harness",
            "intro",
            StepSpecKind::SelfReport,
        )]);
        let on = &wrapt_plugins_api::AlwaysOn;
        let required = pol(&[("acme-harness.intro", StepPolicy::Required)]);
        let list = with_source(&source, &catalog(true, true), &[], &required, on);
        let step = list.iter().find(|s| s.id == "acme-harness.intro").unwrap();
        assert!(step.required);
        assert_eq!(missing(&list), ["acme-harness.intro"]);
        let ticked = with_source(
            &source,
            &catalog(true, true),
            &["acme-harness.intro"],
            &required,
            on,
        );
        assert!(missing(&ticked).is_empty());
        let off = pol(&[("acme-harness.intro", StepPolicy::Off)]);
        let list = with_source(&source, &catalog(true, true), &[], &off, on);
        assert!(!ids(&list).contains(&"acme-harness.intro"));
    }

    #[test]
    fn an_item_named_like_a_core_step_is_dropped_and_a_repeated_one_keeps_the_first() {
        let clash = spec("acme-harness", "granola", StepSpecKind::SelfReport);
        let twin = spec("acme-harness", "key", StepSpecKind::SelfReport);
        let source = Fixed(vec![harness_spec(), clash, twin]);
        let all = entries(&source);
        let found: Vec<_> = all.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(found, ["google", "granola", "github", "acme-harness.key"]);
        assert!(matches!(all[3].kind, EntryKind::Connection { .. }));
    }

    #[test]
    fn the_admin_view_lists_runtime_steps_with_their_owner_and_availability() {
        let source = Fixed(vec![spec(
            "acme-harness",
            "intro",
            StepSpecKind::SelfReport,
        )]);
        let all = entries(&source);
        let step = all.iter().find(|e| e.id == "acme-harness.intro").unwrap();
        let view = admin_view(step, &Policies::new(), &wrapt_plugins_api::AlwaysOn);
        assert_eq!(view.owner, "acme-harness");
        assert!(view.available);
        assert_eq!(view.policy, StepPolicy::Optional);
        let hidden = admin_view(step, &Policies::new(), &Off("acme-harness"));
        assert!(!hidden.available);
    }
}
