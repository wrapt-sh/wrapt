//! What the start dialog needs (plan D3; the capacity preview arrives with the pool, G5). The
//! agents, their models and who can start a thread with each come from the catalogs and the pool
//! (OS5b-1, plan `2026-12-10-threads-model-picker-providers` D3, D4, D8).

use std::collections::BTreeMap;

use wrapt_core::principal::Principal;
use wrapt_core::{Ctx, FieldError, principal::Role};
use wrapt_db::Tx;
use wrapt_threads_api::{
    AgentHostOption, AgentOption, AgentUnavailable, AgentUnavailableCode, Autonomy, BucketProvider,
    CapacityPreview, ImageChannel, ModelOption, RunnerChoices, SandboxSize, SizeOption,
    ThreadAgent, ThreadKind, ThreadOptions, ThreadsError,
};

use super::catalog::{self, AgentCatalog, HostRow, Place};
use super::create::default_size;
use super::{Service, is_agent};
use crate::admission::{SeatConnection, SeatPreview};
use crate::{
    CODEX_ENABLED, DEFAULT_AGENT, LOOP_RESERVED, MAX_RUNNING, OPENCODE_ENABLED, reserved_slots,
};

/// Why a person who holds a restricted data class cannot run OpenCode (ADR-0118 decision 5, D11):
/// its API-key accounts are `external` non-seat endpoints.
pub(crate) const OPENCODE_RESTRICTED: &str = "OpenCode uses API-key accounts, which may not receive restricted data. Start this thread with Claude Code or Codex.";

/// Why a model on an API key is not offered to a holder of a restricted class who may still use the
/// local models (OS5d-1 D6).
const KEY_RESTRICTED: &str = "Not for people who can see restricted data.";

/// Whether the principal holds a restricted data class (`secrets` aside, as for a grant).
pub(crate) fn holds_restricted(principal: &wrapt_core::principal::Principal) -> bool {
    wrapt_authz::effective_classes(principal)
        .iter()
        .any(|c| c != wrapt_core::principal::DataClass::Secrets)
}

/// The autonomy settings the agent supports: Claude Code asks and runs in `auto` mode
/// (*Approve for me*, ADR-0057 control 10); Codex and OpenCode run autonomous only (PRD-04
/// THR-FR-30).
pub(crate) fn autonomy_of(agent: ThreadAgent) -> &'static [Autonomy] {
    match agent {
        ThreadAgent::Claude => &[Autonomy::Autonomous, Autonomy::Ask, Autonomy::Auto],
        ThreadAgent::Codex | ThreadAgent::Opencode => &[Autonomy::Autonomous],
    }
}

/// Whether a turn can run in the agent's plan mode (*Plan first*, TC5): Claude Code's `plan`
/// permission mode, for every model it lists; Codex and OpenCode have none Wrapt uses (OS5b-1 D5:
/// an agent capability, no longer a model's).
pub(crate) const fn plan_mode_of(agent: ThreadAgent) -> bool {
    matches!(agent, ThreadAgent::Claude)
}

/// The agent's name as the screens show it.
pub(crate) const fn agent_label(agent: ThreadAgent) -> &'static str {
    match agent {
        ThreadAgent::Claude => "Claude Code",
        ThreadAgent::Codex => "Codex",
        ThreadAgent::Opencode => "OpenCode",
    }
}

/// The built-in order of the agents.
const AGENTS: [ThreadAgent; 3] = [
    ThreadAgent::Claude,
    ThreadAgent::Codex,
    ThreadAgent::Opencode,
];

/// The wire code of an unavailability, as a `422 /agent` field code carries it.
pub(crate) const fn code_str(code: AgentUnavailableCode) -> &'static str {
    match code {
        AgentUnavailableCode::NotEnabled => "not_enabled",
        AgentUnavailableCode::RestrictedData => "restricted_data",
        AgentUnavailableCode::NotConnected => "not_connected",
        AgentUnavailableCode::SignInExpired => "sign_in_expired",
        AgentUnavailableCode::CliNotFound => "cli_not_found",
    }
}

/// Why the viewer cannot start a thread with `agent`, worded for them (D3). Administrators get the
/// admin page that fixes it; members are never sent to one.
pub(crate) fn unavailable_for(
    code: AgentUnavailableCode,
    agent: ThreadAgent,
    admin: bool,
) -> AgentUnavailable {
    let label = agent_label(agent);
    let account = match agent {
        ThreadAgent::Claude => "a Claude account",
        ThreadAgent::Codex => "a Codex account",
        ThreadAgent::Opencode => "an Anthropic or OpenAI API key",
    };
    let (reason, detail, href) = match code {
        AgentUnavailableCode::NotEnabled => (
            "Not enabled",
            format!("An administrator has turned {label} off."),
            "/admin/threads.settings",
        ),
        AgentUnavailableCode::RestrictedData => {
            ("Restricted data", OPENCODE_RESTRICTED.to_owned(), "")
        }
        AgentUnavailableCode::NotConnected => (
            "Not connected",
            if admin {
                format!("Connect {account} in AI accounts.")
            } else {
                format!("Ask an administrator to connect {account}.")
            },
            "/admin/threads.pool",
        ),
        AgentUnavailableCode::SignInExpired => (
            "Sign-in expired",
            match (agent, admin) {
                (ThreadAgent::Opencode, true) => {
                    "The provider refused the API key. Add a working key in AI accounts.".to_owned()
                }
                (ThreadAgent::Opencode, false) => {
                    "The provider refused the API key. Ask an administrator to add a working key."
                        .to_owned()
                }
                (_, true) => format!(
                    "{} refused the account's sign-in. Sign in again in AI accounts.",
                    agent_name(agent)
                ),
                (_, false) => format!(
                    "{} refused the account's sign-in. Ask an administrator to sign in again.",
                    agent_name(agent)
                ),
            },
            "/admin/threads.pool",
        ),
        AgentUnavailableCode::CliNotFound => (
            "CLI not found",
            format!(
                "{label} is not installed on this computer. Install it, or ask an administrator to; Wrapt checks again when you open this menu."
            ),
            "/admin/threads.runners",
        ),
    };
    AgentUnavailable {
        code,
        reason: reason.to_owned(),
        detail,
        href: (admin && !href.is_empty()).then(|| href.to_owned()),
    }
}

/// What a person may do with each agent wherever it runs (D3): the switches, their data classes
/// and their accounts. Read once per request.
#[derive(Debug, Clone)]
pub(crate) struct AgentAccess {
    admin: bool,
    restricted: bool,
    codex_on: bool,
    opencode_on: bool,
    connections: BTreeMap<BucketProvider, SeatConnection>,
}

impl AgentAccess {
    fn connection(&self, provider: BucketProvider) -> SeatConnection {
        self.connections
            .get(&provider)
            .copied()
            .unwrap_or(SeatConnection::NotConnected)
    }

    /// Whether the person may use an OpenCode vendor: a usable account, and no restricted class,
    /// which an API key may not receive.
    fn vendor_connected(&self, provider: BucketProvider) -> bool {
        !self.restricted && self.connection(provider) == SeatConnection::Connected
    }

    /// The agent's connection: OpenCode is connected when either vendor is.
    fn agent_connection(&self, agent: ThreadAgent) -> SeatConnection {
        let states: &[BucketProvider] = match agent {
            ThreadAgent::Claude => &[BucketProvider::Anthropic],
            ThreadAgent::Codex => &[BucketProvider::Openai],
            ThreadAgent::Opencode => &[BucketProvider::AnthropicApi, BucketProvider::OpenaiApi],
        };
        let states: Vec<SeatConnection> = states.iter().map(|p| self.connection(*p)).collect();
        if states.contains(&SeatConnection::Connected) {
            SeatConnection::Connected
        } else if states.contains(&SeatConnection::SignInExpired) {
            SeatConnection::SignInExpired
        } else {
            SeatConnection::NotConnected
        }
    }

    /// Why the person cannot start a thread with `agent` in `place`: the whole answer there (OS5d-1
    /// D6). On this computer it is what holds everywhere, then a missing CLI; a local model that
    /// OpenCode lists there needs no account, and what a person writes to it stays on this computer,
    /// so neither a missing account nor a restricted class refuses the agent (ADR-0118 D11). The
    /// agent's own grant carries no restricted class either way.
    pub(crate) fn unavailable_in(
        &self,
        agent: ThreadAgent,
        place: Place,
        host_rows: &BTreeMap<ThreadAgent, HostRow>,
    ) -> Option<AgentUnavailable> {
        let everywhere = self.unavailable(agent);
        if place == Place::Image {
            return everywhere;
        }
        let row = host_rows.get(&agent);
        let local = row.is_some_and(|r| r.lists_local_model(agent));
        everywhere
            .filter(|u| {
                !(local
                    && matches!(
                        u.code,
                        AgentUnavailableCode::NotConnected
                            | AgentUnavailableCode::SignInExpired
                            | AgentUnavailableCode::RestrictedData
                    ))
            })
            .or_else(|| {
                row.is_some_and(HostRow::cli_not_found)
                    .then(|| unavailable_for(AgentUnavailableCode::CliNotFound, agent, self.admin))
            })
    }

    /// Why the person cannot start a thread with `agent` on an account, in the order of D3: not
    /// enabled, restricted data, not connected, sign-in expired.
    pub(crate) fn unavailable(&self, agent: ThreadAgent) -> Option<AgentUnavailable> {
        let code = match agent {
            ThreadAgent::Codex if !self.codex_on => AgentUnavailableCode::NotEnabled,
            ThreadAgent::Opencode if !self.opencode_on => AgentUnavailableCode::NotEnabled,
            ThreadAgent::Opencode if self.restricted => AgentUnavailableCode::RestrictedData,
            _ => match self.agent_connection(agent) {
                SeatConnection::Connected => return None,
                SeatConnection::SignInExpired => AgentUnavailableCode::SignInExpired,
                SeatConnection::NotConnected => AgentUnavailableCode::NotConnected,
            },
        };
        Some(unavailable_for(code, agent, self.admin))
    }

    /// Why the person cannot start a thread on this model (OpenCode: a restricted class, or no
    /// usable key of its vendor; a local model needs none).
    pub(crate) fn model_unavailable(&self, agent: ThreadAgent, model: &str) -> Option<String> {
        if agent != ThreadAgent::Opencode {
            return None;
        }
        let provider = crate::pool::provider_for(agent, model)?;
        (!self.vendor_connected(provider)).then(|| {
            if self.restricted {
                KEY_RESTRICTED.to_owned()
            } else if provider == BucketProvider::OpenaiApi {
                "No OpenAI API key is connected.".to_owned()
            } else {
                "No Anthropic API key is connected.".to_owned()
            }
        })
    }

    /// The default model of `agent` in a place whose catalogs are `catalogs` (D4): the agent's own
    /// default. OpenCode reports none, so its default is the first connected vendor's model: the
    /// one with Claude Code's default id, then the one with Codex's, then that vendor's first
    /// listed model. With neither vendor connected it is the first local model (OS5d-1 D6), else
    /// Claude Code's default when listed.
    pub(crate) fn default_model(
        &self,
        agent: ThreadAgent,
        catalogs: &BTreeMap<ThreadAgent, AgentCatalog>,
    ) -> Option<String> {
        let own = catalogs.get(&agent)?;
        if agent != ThreadAgent::Opencode {
            return own.default_spec().map(|m| m.id.clone());
        }
        let preferred = |of: ThreadAgent, vendor: &str| -> Option<String> {
            catalogs
                .get(&of)
                .and_then(AgentCatalog::default_spec)
                .map(|m| format!("{vendor}/{}", m.id))
                .filter(|id| own.listed_model(id).is_some())
        };
        let first_of = |vendor: &str| {
            own.listed()
                .find(|m| m.id.starts_with(&format!("{vendor}/")))
                .map(|m| m.id.clone())
        };
        let anthropic =
            preferred(ThreadAgent::Claude, "anthropic").or_else(|| first_of("anthropic"));
        let openai = preferred(ThreadAgent::Codex, "openai").or_else(|| first_of("openai"));
        if self.vendor_connected(BucketProvider::AnthropicApi)
            && let Some(id) = &anthropic
        {
            return Some(id.clone());
        }
        if self.vendor_connected(BucketProvider::OpenaiApi)
            && let Some(id) = &openai
        {
            return Some(id.clone());
        }
        own.local_model(agent)
            .map(|m| m.id.clone())
            .or_else(|| preferred(ThreadAgent::Claude, "anthropic"))
            .or_else(|| own.default_spec().map(|m| m.id.clone()))
    }

    /// The default agent where the thread runs (D4): the first of `threads.default_agent`, Claude
    /// Code, Codex and OpenCode the person can use there (`usable`), else `threads.default_agent`.
    pub(crate) fn default_agent(
        setting: ThreadAgent,
        usable: impl Fn(ThreadAgent) -> bool,
    ) -> ThreadAgent {
        std::iter::once(setting)
            .chain(AGENTS)
            .find(|agent| usable(*agent))
            .unwrap_or(setting)
    }

    /// The refusal of a create for an agent the person cannot use (D5): `not_enabled` keeps
    /// `agent_unavailable` and `restricted_data` today's sentence; the others are `422 /agent` with
    /// their code and the sentence the picker shows.
    pub(crate) fn refusal(unavailable: &AgentUnavailable) -> ThreadsError {
        match unavailable.code {
            AgentUnavailableCode::NotEnabled => ThreadsError::AgentUnavailable,
            AgentUnavailableCode::RestrictedData => super::invalid("/agent", OPENCODE_RESTRICTED),
            code => ThreadsError::Invalid(vec![FieldError::new(
                "/agent",
                code_str(code),
                unavailable.detail.clone(),
            )]),
        }
    }
}

/// `threads.default_agent` as an agent (Claude Code when it names none).
pub(crate) fn configured_agent(settings: &wrapt_settings::Settings) -> ThreadAgent {
    ThreadAgent::parse(settings.get(&DEFAULT_AGENT).as_str()).unwrap_or(ThreadAgent::Claude)
}

impl Service {
    /// What `principal` may do with each agent: the switches, their classes and, from the pool,
    /// their accounts of every provider.
    pub(crate) async fn access(
        &self,
        tx: &mut Tx,
        principal: &Principal,
    ) -> Result<AgentAccess, ThreadsError> {
        let mut connections = BTreeMap::new();
        for provider in [
            BucketProvider::Anthropic,
            BucketProvider::Openai,
            BucketProvider::AnthropicApi,
            BucketProvider::OpenaiApi,
        ] {
            let state = self
                .deps
                .leases
                .connection(tx, principal.user_id, provider)
                .await?;
            connections.insert(provider, state);
        }
        Ok(AgentAccess {
            admin: principal.role == Role::Admin,
            restricted: holds_restricted(principal),
            codex_on: self.deps.settings.get(&CODEX_ENABLED),
            opencode_on: self.deps.settings.get(&OPENCODE_ENABLED),
            connections,
        })
    }
}

/// The catalogs of every agent in `place`.
pub(crate) fn catalogs_in(
    place: Place,
    rows: &BTreeMap<ThreadAgent, HostRow>,
) -> BTreeMap<ThreadAgent, AgentCatalog> {
    AGENTS
        .iter()
        .map(|agent| (*agent, catalog::catalog_in(place, *agent, rows)))
        .collect()
}

/// The models of a catalog as the picker lists them: the listed ones, never the retired ones, each
/// marked for this viewer (review M4: nothing is removed).
fn listed_options(
    agent: ThreadAgent,
    catalog: &AgentCatalog,
    access: &AgentAccess,
) -> Vec<ModelOption> {
    catalog
        .listed()
        .map(|m| ModelOption {
            id: m.id.clone(),
            label: m.label.clone(),
            efforts: m.efforts.clone(),
            default_effort: m.default_effort,
            fast: m.fast,
            plan_mode: plan_mode_of(agent),
            context_window: None,
            capacity: None,
            unavailable_reason: access.model_unavailable(agent, &m.id),
        })
        .collect()
}

/// What this computer listed: its rows, and the catalogs read from them.
#[derive(Clone, Copy)]
struct HostListings<'a> {
    catalogs: &'a BTreeMap<ThreadAgent, AgentCatalog>,
    rows: &'a BTreeMap<ThreadAgent, HostRow>,
}

/// The agent's option: the image catalog at the top level (older clients use it everywhere), the
/// host's own when the host runner is offered and this computer listed the agent or tried to.
fn agent_option(
    agent: ThreadAgent,
    access: &AgentAccess,
    now: wrapt_core::Timestamp,
    image: &BTreeMap<ThreadAgent, AgentCatalog>,
    host: Option<HostListings<'_>>,
) -> AgentOption {
    let unavailable = access.unavailable(agent);
    let model_options = image
        .get(&agent)
        .map(|c| listed_options(agent, c, access))
        .unwrap_or_default();
    let host = host.and_then(|HostListings { catalogs, rows }| {
        let row = rows.get(&agent)?;
        let model_options = catalogs
            .get(&agent)
            .map(|c| listed_options(agent, c, access))
            .unwrap_or_default();
        Some(AgentHostOption {
            // The whole answer for this computer (OS5d-1 D6). A current `cli_not_found` makes the
            // agent unusable here, even when an older listing is kept for the threads that already
            // run on it.
            unavailable: access.unavailable_in(agent, Place::Host, rows),
            check: row.check(now),
            default_model: access.default_model(agent, catalogs).unwrap_or_default(),
            models: model_options.iter().map(|m| m.id.clone()).collect(),
            model_options,
            models_listed_at: row.listed_at,
            models_version: row.catalog.as_ref().and_then(|c| c.version.clone()),
        })
    });
    AgentOption {
        agent,
        label: agent_label(agent).to_owned(),
        default_model: access.default_model(agent, image).unwrap_or_default(),
        models: model_options.iter().map(|m| m.id.clone()).collect(),
        model_options,
        autonomy: autonomy_of(agent).to_vec(),
        disabled_reason: unavailable.as_ref().map(|u| u.detail.clone()),
        models_version: image.get(&agent).and_then(|c| c.version.clone()),
        unavailable,
        host,
    }
}

fn size_label(size: SandboxSize) -> &'static str {
    match size {
        SandboxSize::S2x8 => "2 vCPU - 8 GB",
        SandboxSize::S4x16 => "4 vCPU - 16 GB",
        SandboxSize::S8x32 => "8 vCPU - 32 GB",
        SandboxSize::S16x64 => "16 vCPU - 64 GB",
    }
}

impl Service {
    pub(crate) async fn options_for(&self, cx: &Ctx) -> Result<ThreadOptions, ThreadsError> {
        let principal = cx.principal();
        let guest = principal.role == Role::Guest;
        // The viewer's accounts and this computer's listings, read once.
        let (access, host_rows) = {
            let mut tx = self.begin(cx).await?;
            let access = self.access(&mut tx, principal).await?;
            let rows = catalog::host_rows(&mut tx)
                .await
                .map_err(ThreadsError::from)?;
            (access, rows)
        };
        // A listing that is missing, old or failed is refreshed in the background (D2).
        catalog::nudge(&self.deps, &host_rows, cx.now()).await;
        let default_size = default_size(&self.deps.settings);
        let sizes = SandboxSize::ALL
            .iter()
            .map(|size| SizeOption {
                size: *size,
                label: size_label(*size).into(),
                default: *size == default_size,
                disabled_reason: (*size == SandboxSize::S16x64 && principal.role != Role::Admin)
                    .then(|| "The largest size is for administrators.".to_owned()),
            })
            .collect();
        // The picker's data: one snapshot for the runners and every default (OV4e D2).
        let viewer = crate::runner::choice::Viewer {
            user: principal.user_id.as_uuid(),
            admin: principal.role == Role::Admin,
        };
        let (mut runners, default_runner, projects) = if guest {
            (Vec::new(), None, Vec::new())
        } else {
            let mut tx = self.begin(cx).await?;
            let snapshot = crate::runner::choice::Snapshot::load(&mut tx, cx.now()).await?;
            let instance = crate::runner::resolve::instance_default(&mut tx, &self.deps).await?;
            let projects =
                super::projects::live_options(self, cx, &mut tx, &snapshot, viewer).await?;
            (
                snapshot.options(viewer),
                instance.and_then(|n| snapshot.reference(&n, viewer)),
                projects,
            )
        };
        // The agents: the image catalog for every runner, and this computer's own listing when the
        // host runner is offered. Usable agents first, each group in built-in order.
        let image = catalogs_in(Place::Image, &host_rows);
        let host_catalogs = catalogs_in(Place::Host, &host_rows);
        // Every host runner runs on this computer (the server's configuration file enables them),
        // not only the managed one; create checks by the kind too.
        let host = runners
            .iter()
            .any(|r| r.kind == "host")
            .then_some(HostListings {
                catalogs: &host_catalogs,
                rows: &host_rows,
            });
        let mut agents: Vec<AgentOption> = AGENTS
            .iter()
            .map(|agent| agent_option(*agent, &access, cx.now(), &image, host))
            .collect();
        agents.sort_by_key(|a| {
            a.unavailable.is_some() && a.host.as_ref().is_none_or(|h| h.unavailable.is_some())
        });
        let max = self.deps.settings.get(&MAX_RUNNING);
        let reserved = reserved_slots(self.deps.settings.get(&LOOP_RESERVED), max);
        let capacity = self
            .capacity_previews(cx, max, reserved, &mut agents, None)
            .await?;
        // Whether a thread starts now depends on its runner: a Codex login is shared only by
        // threads on one host runner (ADR-0054, 2026-12-09). The composer reads the entry of the
        // runner it resolved.
        for runner in &mut runners {
            runner.capacity = self
                .capacity_previews(cx, max, reserved, &mut agents, Some(&runner.name))
                .await?;
        }
        let default_agent =
            AgentAccess::default_agent(configured_agent(&self.deps.settings), |a| {
                access.unavailable(a).is_none()
            });
        Ok(ThreadOptions {
            default_agent,
            agents,
            sizes,
            image_channels: vec![ImageChannel::Stable, ImageChannel::Canary],
            projects,
            skills: if guest {
                Vec::new()
            } else {
                let mut tx = self.begin(cx).await?;
                super::skillset::options(&mut tx).await?
            },
            runners,
            default_runner,
            capacity_note: (reserved >= max)
                .then(|| "Capacity is reserved for loop runs".to_owned()),
            capacity,
        })
    }
}

impl Service {
    /// The capacity line of the dialog per agent (THR-FR-124): whether the thread starts now or
    /// queues on `runner` (`None`: no runner, the conservative answer for a Codex login). It never
    /// names a bucket or its headroom: pool detail is admin-only (ADR-0054). A provider that cannot
    /// say (no pool) shows none. The reason of a queue stays the runner-less one, as before: the
    /// runner's own state has its own note. The models' own lines in `agents` are written by the
    /// runner-less call only (see below).
    async fn capacity_previews(
        &self,
        cx: &Ctx,
        max: u32,
        reserved: u32,
        agents: &mut [AgentOption],
        runner: Option<&str>,
    ) -> Result<BTreeMap<ThreadAgent, CapacityPreview>, ThreadsError> {
        let mut tx = self.begin(cx).await?;
        let owner = cx.principal().user_id;
        let occupied = crate::admission::occupancy(&mut tx, None).await?;
        let interactive_cap = i64::from(max.saturating_sub(reserved));
        let vm_full = occupied.total >= i64::from(max) || occupied.interactive >= interactive_cap;
        let mut out = BTreeMap::new();
        for option in agents.iter_mut() {
            let provider = crate::pool::provider_for(option.agent, &option.default_model);
            let Some(preview) = self
                .seat_preview(&mut tx, owner, option, provider, runner, vm_full)
                .await?
            else {
                return Ok(BTreeMap::new());
            };
            out.insert(option.agent, preview);
            // A model's own line is the runner-less answer: it differs from the agent's line only
            // for OpenCode's API-key accounts, whose slots do not depend on the runner (only a
            // Codex login's do, ADR-0054 2026-12-09), so a runner's call leaves the models alone.
            if runner.is_some() {
                continue;
            }
            // A model whose seats differ from the default model's carries its own line (OpenCode:
            // one vendor's API-key accounts per model, ADR-0118 OS5c-1).
            for index in 0..option.model_options.len() {
                let model =
                    crate::pool::provider_for(option.agent, &option.model_options[index].id);
                if model == provider {
                    continue;
                }
                let own = self
                    .seat_preview(&mut tx, owner, option, model, None, vm_full)
                    .await?;
                option.model_options[index].capacity = own;
            }
            if option.model_options.iter().any(|m| m.capacity.is_some()) {
                let default = out.get(&option.agent).cloned();
                for model in &mut option.model_options {
                    if model.capacity.is_none() {
                        model.capacity.clone_from(&default);
                    }
                }
            }
            // This computer's models carry their own lines the same way: a host
            // listing can hold models of a vendor the image default does not use.
            let host_providers: Vec<Option<BucketProvider>> = option
                .host
                .as_ref()
                .map(|h| {
                    h.model_options
                        .iter()
                        .map(|m| crate::pool::provider_for(option.agent, &m.id))
                        .collect()
                })
                .unwrap_or_default();
            if host_providers.iter().any(|p| *p != provider) {
                let mut lines: BTreeMap<Option<BucketProvider>, Option<CapacityPreview>> =
                    BTreeMap::new();
                lines.insert(provider, out.get(&option.agent).cloned());
                for model_provider in &host_providers {
                    if !lines.contains_key(model_provider) {
                        let own = self
                            .seat_preview(&mut tx, owner, option, *model_provider, None, vm_full)
                            .await?;
                        lines.insert(*model_provider, own);
                    }
                }
                if let Some(host) = option.host.as_mut() {
                    for (model, model_provider) in
                        host.model_options.iter_mut().zip(&host_providers)
                    {
                        model.capacity = lines.get(model_provider).cloned().flatten();
                    }
                }
            }
        }
        // One agent busy while another is free: say which.
        let free: Vec<ThreadAgent> = out
            .iter()
            .filter(|(_, p)| !p.would_queue)
            .map(|(a, _)| *a)
            .collect();
        if let [only_free] = free.as_slice() {
            for (agent, preview) in &mut out {
                let enabled = agents
                    .iter()
                    .any(|o| o.agent == *agent && o.disabled_reason.is_none());
                if preview.would_queue && enabled {
                    preview.message = format!(
                        "{} capacity is busy ({} is free)",
                        agent_name(*agent),
                        agent_name(*only_free)
                    );
                }
            }
        }
        Ok(out)
    }

    /// The capacity line for `option`'s agent on `provider`'s seats for a thread on `runner`
    /// (`None`: no runner); `None` when the seat provider cannot say (no pool).
    async fn seat_preview(
        &self,
        tx: &mut wrapt_db::Tx,
        owner: wrapt_core::id::UserId,
        option: &AgentOption,
        provider: Option<BucketProvider>,
        runner: Option<&str>,
        vm_full: bool,
    ) -> Result<Option<CapacityPreview>, ThreadsError> {
        // A local model waits for no account (OS5d-1 D3): only the slots count.
        let free = match provider {
            Some(provider) => {
                let seat = self.deps.leases.preview(tx, owner, provider, runner);
                match seat.await? {
                    SeatPreview::Unknown => return Ok(None),
                    SeatPreview::Free { .. } => true,
                    SeatPreview::None => false,
                }
            }
            None => true,
        };
        Ok(Some(match free {
            _ if provider.is_some() && option.disabled_reason.is_some() => {
                busy(format!("{} is not available.", agent_name(option.agent)))
            }
            true if !vm_full => CapacityPreview {
                message: "Starts now.".to_owned(),
                would_queue: false,
                reason: None,
            },
            _ => {
                // The reason comes from the function a queued thread uses (D16.2).
                let reason = crate::admission::queue_reason_for(
                    tx,
                    &self.deps,
                    ThreadKind::Interactive,
                    owner,
                    provider,
                    None,
                    None,
                )
                .await?;
                CapacityPreview {
                    reason: Some(reason.0),
                    ..busy("All capacity is busy; the thread will queue.".to_owned())
                }
            }
        }))
    }
}

fn agent_name(agent: ThreadAgent) -> &'static str {
    match agent {
        ThreadAgent::Claude => "Claude",
        ThreadAgent::Codex => "Codex",
        ThreadAgent::Opencode => "OpenCode",
    }
}

fn busy(message: String) -> CapacityPreview {
    CapacityPreview {
        would_queue: true,
        reason: None,
        message,
    }
}

impl Service {
    /// `GET /threads/runners`: the runners the caller may name and the defaults that apply
    /// (humans only; a project the person cannot see is `404`).
    pub(crate) async fn runner_choices_for(
        &self,
        cx: &Ctx,
        project: Option<&str>,
    ) -> Result<RunnerChoices, ThreadsError> {
        let principal = cx.principal();
        if is_agent(cx) {
            return Err(ThreadsError::Forbidden);
        }
        let key = project.map(str::trim).filter(|p| !p.is_empty());
        let project_id = match key {
            Some(key) => Some(
                self.project_for(principal, Some(key), false)
                    .await?
                    .project
                    .id
                    .as_uuid(),
            ),
            None => None,
        };
        let viewer = crate::runner::choice::Viewer {
            user: principal.user_id.as_uuid(),
            admin: principal.role == Role::Admin,
        };
        if principal.role == Role::Guest {
            return Ok(RunnerChoices {
                items: Vec::new(),
                instance_default: None,
                project_default: None,
            });
        }
        let mut tx = self.begin(cx).await?;
        Ok(
            crate::runner::choice::choices(&mut tx, &self.deps, viewer, project_id, cx.now())
                .await?,
        )
    }
}
