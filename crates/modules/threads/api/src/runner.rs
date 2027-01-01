//! Runner profile types shared by the core and the admin API (OS4b, ADR-0117 section 5).

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::{Ctx, Timestamp, Version};

use crate::ThreadsError;

/// Who may name a profile when creating a thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AllowedMode {
    /// Every member.
    Everyone,
    /// Administrators only.
    Admins,
    /// The listed people (and administrators).
    Listed,
}

/// The `allowed_for` field of a runner profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AllowedFor {
    /// The mode.
    pub mode: AllowedMode,
    /// The people of `listed` mode, by user id.
    #[serde(default)]
    pub users: Vec<Uuid>,
}

impl Default for AllowedFor {
    fn default() -> Self {
        Self {
            mode: AllowedMode::Everyone,
            users: Vec::new(),
        }
    }
}

impl AllowedFor {
    /// Whether the person (an administrator or not) may name the profile.
    #[must_use]
    pub fn permits(&self, user: Uuid, admin: bool) -> bool {
        match self.mode {
            AllowedMode::Everyone => true,
            AllowedMode::Admins => admin,
            AllowedMode::Listed => admin || self.users.contains(&user),
        }
    }
}

/// The capability matrix of a profile (ADR-0117 section 3, Capabilities v2), read from what the
/// control plane announced. A field is `null` until a control plane has announced the profile.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RunnerCapabilities {
    /// `process`, `container`, `userns`, `sandboxed-runtime` or `vm`.
    pub isolation: Option<String>,
    /// `volume`, `directory` or `none`.
    pub persistence: Option<String>,
    /// Whether the cold tier (snapshots) exists.
    pub snapshots: Option<bool>,
    /// `copy` or `native`.
    pub snapshot_kind: Option<String>,
    /// `none`, `unprivileged`, `privileged-vm` or `host-daemon`.
    pub docker_in_thread: Option<String>,
    /// `tunnel`, `vendor-terminal` or `none`.
    pub console: Option<String>,
    /// `open`, `host-guard`, `provider-allowlist` or `proxy`.
    pub egress: Option<String>,
    /// `lan`, `forwarded` or `public`.
    pub reachability: Option<String>,
    /// `exec` or `dial-out`.
    pub guest_transport: Option<String>,
    /// `tmpfs`, `memory` or `vendor-visible`.
    pub secrets: Option<String>,
    /// `oci`, `vendor-template` or `host-toolchain`.
    pub image: Option<String>,
    /// The longest session the vendor allows, when there is a limit.
    pub max_session_hours: Option<u32>,
}

impl RunnerCapabilities {
    /// Reads the matrix from the stored capabilities document.
    #[must_use]
    pub fn from_json(capabilities: &serde_json::Value) -> Self {
        let text = |key: &str| {
            capabilities
                .get(key)
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        };
        Self {
            isolation: text("isolation"),
            persistence: text("persistence"),
            snapshots: capabilities
                .get("snapshots")
                .and_then(serde_json::Value::as_bool),
            snapshot_kind: text("snapshot_kind"),
            docker_in_thread: text("docker_in_thread"),
            console: text("console"),
            egress: text("egress"),
            reachability: text("reachability"),
            guest_transport: text("guest_transport"),
            secrets: text("secrets"),
            image: text("image"),
            max_session_hours: capabilities
                .get("max_session_hours")
                .and_then(serde_json::Value::as_u64)
                .and_then(|n| u32::try_from(n).ok()),
        }
    }

    /// The egress badge value: what the runner declares, `open` when it declares nothing (every
    /// runner is open today).
    #[must_use]
    pub fn egress_badge(&self) -> String {
        self.egress.clone().unwrap_or_else(|| "open".to_owned())
    }
}

/// The capability facts of the runner a thread's sandbox is pinned to (OS4b-3), for the thread
/// header badge. Facts only: no configuration and no secret reference ever appears here.
/// `isolation`, `persistence`, `snapshots` and `docker_in_thread` are absent until a control
/// plane announced the profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ThreadRunner {
    /// The profile name.
    pub name: String,
    /// `docker`, `k8s`, `host`; `unannounced` for an implicit `default` no control plane
    /// announced yet.
    pub kind: String,
    /// `process`, `container`, `userns`, `sandboxed-runtime` or `vm`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<String>,
    /// `volume`, `directory` or `none`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persistence: Option<String>,
    /// Whether the cold tier (snapshots) exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshots: Option<bool>,
    /// `none`, `unprivileged`, `privileged-vm` or `host-daemon`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docker_in_thread: Option<String>,
    /// The egress badge: `open`, `host-guard`, `provider-allowlist` or `proxy`.
    pub egress: String,
    /// `tunnel`, `vendor-terminal` or `none` (ADR-0117 section 3): `none` means chat only, so the
    /// screens hide the Console tab and *Connect*. A host runner says `tunnel` only when its
    /// control plane gives its machines a tunnel and finds tmux (ADR-0117, LC1). Absent until a
    /// control plane announced the profile. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub console: Option<String>,
    /// Whether this thread's agent has a console on its machine (OS5c-2): OpenCode has one only
    /// where the machine's software opens it. The screens show the Console tab and *Connect* when
    /// this is `true` and `console` is not `none`. Absent from an older server, where Claude Code
    /// and Codex have one. Additive; set in the thread detail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_console: Option<bool>,
    /// For a `host` profile: `server-user` or the configured `agent_user`. Absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs_as: Option<String>,
    /// The runner's state now (OV4e). Additive; set in the thread detail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<crate::RunnerState>,
    /// When the lease was last renewed (OV4e). Additive; absent when it never was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<Timestamp>,
    /// Set while the runner's computer runs again and waits until no call of before can still
    /// run: when it takes its threads back. `state` is `offline` until then. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starting_until: Option<Timestamp>,
    /// Threads running on the runner now (OV4e). Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running: Option<i64>,
    /// The `max_running` the runner announced (OV4e). Additive; absent for no cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_running: Option<u32>,
}

impl ThreadRunner {
    /// The summary of a profile: its name and kind, what it announced, and (host only) who the
    /// agent runs as. An `unannounced` profile gives the name and kind only.
    #[must_use]
    pub fn from_profile(
        name: &str,
        kind: &str,
        capabilities: &RunnerCapabilities,
        runs_as: Option<String>,
    ) -> Self {
        let announced = kind != "unannounced";
        Self {
            name: name.to_owned(),
            kind: kind.to_owned(),
            isolation: capabilities.isolation.clone().filter(|_| announced),
            persistence: capabilities.persistence.clone().filter(|_| announced),
            snapshots: capabilities.snapshots.filter(|_| announced),
            docker_in_thread: capabilities.docker_in_thread.clone().filter(|_| announced),
            egress: capabilities.egress_badge(),
            console: capabilities.console.clone().filter(|_| announced),
            agent_console: None,
            runs_as,
            state: None,
            last_seen: None,
            starting_until: None,
            running: None,
            max_running: None,
        }
    }
}

/// One of the seven things the host-worktree runner can never be allowed to do (ADR-0117
/// section 4), as the admin screen lists them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Prohibition {
    /// 1 to 7, the number in the ADR.
    pub n: u8,
    /// A short title.
    pub title: String,
    /// `enforced`: the runner refuses in code and a test covers the refusal.
    pub status: String,
}

/// The seven prohibitions of the host-worktree runner, in order, each `enforced`.
#[must_use]
pub fn host_prohibitions() -> Vec<Prohibition> {
    [
        "Run on a shared server",
        "Run as the server's own OS user without saying so",
        "Read the server's secrets",
        "Reach a container socket",
        "Run unattended Loops",
        "Serve another person's thread",
        "Skip the audit",
    ]
    .iter()
    .zip(1u8..)
    .map(|(title, n)| Prohibition {
        n,
        title: (*title).to_owned(),
        status: "enforced".to_owned(),
    })
    .collect()
}

/// A runner profile as the admin API shows it. No secret value ever appears: `secret_refs` maps
/// a setting to the reference name the control plane resolves itself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct RunnerProfile {
    /// The name.
    pub name: String,
    /// `docker` or `k8s`; `unannounced` for an implicit `default` no control plane announced yet.
    pub kind: String,
    /// Whether new threads may start on it.
    pub enabled: bool,
    /// Created by a control plane's announce, not by an administrator.
    pub implicit: bool,
    /// Whether it is the instance default now.
    pub is_default: bool,
    /// How many projects name it as their default.
    pub project_override_count: i64,
    /// Who may name it when starting a thread.
    pub allowed_for: AllowedFor,
    /// `shared` or `isolated`: whether threads of different people share the backend. Derived.
    pub cross_thread: String,
    /// Whether an administrator acknowledged the shared-backend risk.
    pub acknowledged: bool,
    /// When.
    pub acknowledged_at: Option<Timestamp>,
    /// Who.
    #[schema(value_type = Option<String>, format = Uuid)]
    pub acknowledged_by: Option<UserId>,
    /// A shared profile that serves several people without an acknowledgement.
    pub acknowledgement_missing: bool,
    /// What the runner declared.
    pub capabilities: RunnerCapabilities,
    /// The egress badge: `open`, `host-guard`, `provider-allowlist` or `proxy`.
    pub egress_badge: String,
    /// How the runner is doing, from its lease (OV4a). Additive.
    pub health: crate::RunnerHealth,
    /// When the lease was last renewed; `null` when no control plane ever polled. Additive.
    pub last_seen: Option<Timestamp>,
    /// Set while the runner's computer runs again and waits until no call of before can still
    /// run: when it takes its threads back. `state` is `offline` until then. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starting_until: Option<Timestamp>,
    /// Threads running on the runner now (the same count admission uses). Additive.
    pub running: i64,
    /// The `max_running` the runner announced; `null` for no cap. Additive.
    pub max_running: Option<u32>,
    /// The one state vocabulary (OV4e): online, full, offline, never_seen, disabled, draining or
    /// retired. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<crate::RunnerState>,
    /// While draining: since when. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draining_since: Option<Timestamp>,
    /// When the profile was unpaired (retired); absent otherwise. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retired_at: Option<Timestamp>,
    /// An unpaired profile whose accounts were not all signed out yet: `:unpair` again retries.
    /// Additive.
    #[serde(default)]
    pub signout_pending: bool,
    /// The non-secret configuration.
    #[schema(value_type = Object)]
    pub config: serde_json::Value,
    /// Reference names (`env:NAME` or `file:NAME`), never values.
    #[schema(value_type = Object)]
    pub secret_refs: serde_json::Value,
    /// The backend the profile points at, once known.
    pub backend_identity: Option<String>,
    /// The version (`ETag`).
    pub version: Version,
    /// When it last changed.
    pub updated_at: Timestamp,
    /// For a `host` profile: the seven prohibitions and their status (OS4d). Empty for every
    /// other kind. Additive.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prohibitions: Vec<Prohibition>,
    /// For a `host` profile: who the agent runs as, `server-user` (the server's own user, with
    /// its files) or the configured `agent_user` (OS4d). Absent for every other kind. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs_as: Option<String>,
    /// The latest pending or confirmed pairing of a machine with this profile (OV4b). Absent for
    /// a profile no machine was paired with. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pairing: Option<crate::RunnerPairingSummary>,
    /// The cloud server the profile runs on, when Wrapt created it (OV4d). Absent for every
    /// other profile. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<crate::RunnerServerRef>,
}

/// `GET /admin/runners`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct RunnerList {
    /// Every profile, by name.
    pub items: Vec<RunnerProfile>,
    /// The instance default; `null` when none is chosen.
    pub instance_default: Option<String>,
}

/// `POST /admin/runners`: a new explicit profile. Created disabled unless `enabled`; a shared
/// profile on an instance with several people is enabled with `:enable` and an acknowledgement.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RunnerInput {
    /// Lowercase letters, digits and `-`, starting with a letter, up to 40.
    pub name: String,
    /// `docker`, `k8s` or `host`. `host` is refused unless the server configuration file enables
    /// `[runners.host]`. Sandbox services are not available in this release.
    pub kind: String,
    /// The non-secret settings of the kind.
    #[serde(default)]
    #[schema(value_type = Object)]
    pub config: serde_json::Value,
    /// Setting to reference: `docker` takes `host`, `k8s` takes `kubeconfig`. A reference is
    /// `env:NAME` (an environment variable of the control plane) or `file:NAME` (a file under its
    /// secrets directory). A secret value is refused.
    #[serde(default)]
    #[schema(value_type = Object)]
    pub secret_refs: serde_json::Value,
    /// Who may name it at thread creation (default everyone).
    #[serde(default)]
    pub allowed_for: Option<AllowedFor>,
    /// Create it enabled (default false).
    #[serde(default)]
    pub enabled: bool,
}

/// `PATCH /admin/runners/{name}`: a merge patch. Object members are merged by key and a `null`
/// member removes the key.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RunnerPatch {
    /// Config keys to set or, with `null`, remove.
    #[serde(default)]
    #[schema(value_type = Option<Object>)]
    pub config: Option<serde_json::Value>,
    /// Reference names to set or, with `null`, remove.
    #[serde(default)]
    #[schema(value_type = Option<Object>)]
    pub secret_refs: Option<serde_json::Value>,
    /// Who may name it.
    #[serde(default)]
    pub allowed_for: Option<AllowedFor>,
    /// For clients that cannot set `If-Match`.
    #[serde(default)]
    #[schema(value_type = Option<i64>)]
    pub expected_version: Option<Version>,
}

/// `POST /admin/runners/{name}:enable`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EnableRunner {
    /// Acknowledges that threads of different people share this backend. Needed once, to enable
    /// a `shared` profile on an instance with more than one person.
    #[serde(default)]
    pub acknowledge: bool,
}

/// `PATCH /admin/runners/{name}/secrets/{secret}`: the value of a `store:{secret}` secret. Write
/// only: no endpoint returns it. `Debug` is redacted and the type has no `Serialize`.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetRunnerSecret {
    /// The secret value (1 byte to 64 KiB).
    #[schema(value_type = String, format = Password)]
    pub value: crate::internal::SeatSecret,
}

/// `GET /admin/runners/{name}/secrets`: the names set for a profile, never a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RunnerSecretNames {
    /// The secret names, sorted.
    pub names: Vec<String>,
}

/// `POST /admin/runners:setDefault`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetDefaultRunner {
    /// The profile; `null` stores an explicit "none" (threads cannot start until one is chosen).
    pub name: Option<String>,
}

/// `POST /admin/runners:setProjectDefault`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetProjectDefaultRunner {
    /// The project, by slug or id.
    pub project: String,
    /// The profile; `null` removes the project's default so the instance default applies.
    pub name: Option<String>,
}

/// A runner the viewer may name for a new thread, as the member-facing picker shows it (OV4e,
/// plan D1). Names and facts only: never configuration, secret references, backend identity or
/// accounts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RunnerOption {
    /// The profile name.
    pub name: String,
    /// `docker`, `k8s`, `host`.
    pub kind: String,
    /// The runner's state now: `online`, `full`, `offline`, `never_seen` or `draining` (disabled
    /// and retired runners are never listed).
    pub state: crate::RunnerState,
    /// When the lease was last renewed; absent when it never was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<Timestamp>,
    /// Set while the runner's computer runs again and waits until no call of before can still
    /// run: when it takes its threads back. `state` is `offline` until then. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starting_until: Option<Timestamp>,
    /// Threads running on the runner now.
    pub running: i64,
    /// The `max_running` the runner announced; absent for no cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_running: Option<u32>,
    /// True for the managed local runner (ADR-0117 section 4, ADR-0123 section 3): the
    /// composer shows it as *Worktree* under "This computer" (threads-composer TC3).
    #[serde(default)]
    pub local: bool,
    /// The guest capabilities a new thread on this runner can use (threads-composer E6), such
    /// as `start_from_v1`: what the runner's guests announced most recently. A host runner, and
    /// a runner no guest has reported on yet, list every capability this server knows.
    #[serde(default)]
    pub guest_capabilities: Vec<String>,
    /// The start dialog's capacity line per agent for a thread on this runner (THR-FR-124):
    /// a Codex login is shared only by threads on one host runner (ADR-0054, 2026-12-09), so
    /// whether a thread starts now depends on the runner. The composer reads the entry of the
    /// runner it resolved and falls back to `ThreadOptions.capacity`. Additive; empty (omitted)
    /// when the server has no seat pool.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub capacity: std::collections::BTreeMap<crate::ThreadAgent, crate::CapacityPreview>,
}

/// A default runner as the viewer sees it, whatever its state (OV4e, plan D1), so a
/// screen can say why it cannot be used. Names and state only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RunnerRef {
    /// The profile name.
    pub name: String,
    /// The runner's state now; `retired` or `disabled` included.
    pub state: crate::RunnerState,
    /// When the lease was last renewed; absent when it never was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<Timestamp>,
    /// Set while the runner's computer runs again and waits until no call of before can still
    /// run: when it takes its threads back. `state` is `offline` until then. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starting_until: Option<Timestamp>,
    /// Whether `allowed_for` permits the viewer to name it.
    pub allowed: bool,
}

/// `GET /threads/runners?project=`: the runners the viewer may name and the two defaults that
/// apply (OV4e, plan D2), for project settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RunnerChoices {
    /// The same items as `ThreadOptions.runners`.
    pub items: Vec<RunnerOption>,
    /// The instance default, `null` when none.
    pub instance_default: Option<RunnerRef>,
    /// The project's default, `null` when it has none (or no project was asked for).
    pub project_default: Option<RunnerRef>,
}

/// The instance default after `:setDefault`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RunnerDefault {
    /// The profile, or `null` for none.
    pub name: Option<String>,
}

/// A project's default after `:setProjectDefault`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ProjectRunnerDefault {
    /// The project id.
    pub project: Uuid,
    /// The profile, or `null` when removed.
    pub name: Option<String>,
}

/// The runner profile admin API (OS4b, ADR-0117 section 5). Administrators only, never an agent;
/// setting the default and enabling a `shared` profile also need a recent sign-in.
#[wrapt_core::contract]
#[async_trait]
pub trait ThreadsRunnerAdmin: Send + Sync {
    /// Every profile and the instance default.
    async fn list_runners(&self, cx: &Ctx) -> Result<RunnerList, ThreadsError>;
    /// One profile.
    async fn get_runner(&self, cx: &Ctx, name: &str) -> Result<RunnerProfile, ThreadsError>;
    /// Creates an explicit profile.
    async fn create_runner(
        &self,
        cx: &Ctx,
        input: RunnerInput,
    ) -> Result<RunnerProfile, ThreadsError>;
    /// Changes a profile (`expected` is the `If-Match` version).
    async fn update_runner(
        &self,
        cx: &Ctx,
        name: &str,
        patch: RunnerPatch,
        expected: Option<Version>,
    ) -> Result<RunnerProfile, ThreadsError>;
    /// Stops new starts on a profile; sandboxes already pinned keep being served.
    async fn disable_runner(&self, cx: &Ctx, name: &str) -> Result<RunnerProfile, ThreadsError>;
    /// Stops new threads from choosing a profile; threads already pinned to it keep running
    /// (administrators, with a recent sign-in; idempotent).
    async fn drain_runner(&self, cx: &Ctx, name: &str) -> Result<RunnerProfile, ThreadsError>;
    /// Unpairs (retires) a profile for good (administrators, with a recent sign-in): refused
    /// for the managed local runner and while threads run on it; on a retired profile it only
    /// retries a pending sign-out of its control-plane accounts (idempotent).
    async fn unpair_runner(&self, cx: &Ctx, name: &str) -> Result<RunnerProfile, ThreadsError>;
    /// Allows new starts on a profile. It becomes the instance default while there is none and
    /// nobody ever chose one (a chosen "none" stays; a temporary runner never does).
    async fn enable_runner(
        &self,
        cx: &Ctx,
        name: &str,
        input: EnableRunner,
    ) -> Result<RunnerProfile, ThreadsError>;
    /// Sets (or, with `None`, clears to an explicit "none") the instance default.
    async fn set_default_runner(
        &self,
        cx: &Ctx,
        input: SetDefaultRunner,
    ) -> Result<RunnerDefault, ThreadsError>;
    /// Sets or removes a project's default.
    async fn set_project_default_runner(
        &self,
        cx: &Ctx,
        input: SetProjectDefaultRunner,
    ) -> Result<ProjectRunnerDefault, ThreadsError>;
    /// Stores or rotates the secret `secret` of a profile (administrators, with a recent
    /// sign-in). Write only; the value is never returned or recorded.
    async fn set_runner_secret(
        &self,
        cx: &Ctx,
        name: &str,
        secret: &str,
        #[in_process = "keys stay in the server"] input: SetRunnerSecret,
    ) -> Result<(), ThreadsError>;
    /// Removes the secret `secret` of a profile (administrators, with a recent sign-in).
    async fn delete_runner_secret(
        &self,
        cx: &Ctx,
        name: &str,
        secret: &str,
    ) -> Result<(), ThreadsError>;
    /// The names of the secrets set for a profile (administrators); never a value.
    async fn list_runner_secrets(
        &self,
        cx: &Ctx,
        name: &str,
    ) -> Result<RunnerSecretNames, ThreadsError>;
}

// ---- The managed local runner seam (OV2, ADR-0123 section 3) --------------------------------

/// Where the managed local runner is in its life (`GET /admin/local-runner`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LocalRunnerState {
    /// Not switched on, or stopped.
    #[default]
    Off,
    /// Switched on; the controller is being started.
    Starting,
    /// The controller runs and has announced its profile.
    Running,
    /// It could not be kept running (see `last_error`).
    Failed,
    /// Being stopped: the supervisor waits for the profile's sandboxes to end.
    Stopping,
}

/// The state of the managed local runner and the last error line, if any.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct LocalRunnerStatus {
    /// The state.
    pub state: LocalRunnerState,
    /// The last error line of the controller or the supervisor; never a secret.
    pub last_error: Option<String>,
}

/// Whether the toolchain bundle is there.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ToolchainFacts {
    /// This build cannot say (the seam's refusing default).
    #[default]
    Unavailable,
    /// No verified bundle was found; `detail` names the missing entry or the searched places.
    Missing {
        /// What is missing.
        detail: String,
    },
    /// A verified bundle.
    Verified {
        /// Where it is.
        dir: String,
    },
}

/// What the server knows about this machine for the managed local runner.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct LocalRunnerFacts {
    /// Whether this server can run the managed local runner at all (the seam is implemented).
    pub available: bool,
    /// The server runs as root.
    pub is_root: bool,
    /// The server runs in a container; `None` when that cannot be told (treated as a container).
    pub in_container: Option<bool>,
    /// The tools found on the server's `PATH` (`git`, `tmux`, `node`, `claude`, `codex`,
    /// `wrapt-sandbox`, `wrapt-threadd`).
    pub tools_found: Vec<String>,
    /// The required tools that were not found.
    pub tools_missing: Vec<String>,
    /// The toolchain bundle.
    pub toolchain: ToolchainFacts,
    /// Whether the server's **configured** public origin is a loopback address. It comes from
    /// the configuration, never from a request, so a reverse proxy cannot fake it.
    pub public_origin_loopback: bool,
    /// The managed run root, absolute, as the server will use it; `None` when unknown.
    pub run_root: Option<String>,
    /// The directories the run root must not overlap: the configuration, data and files
    /// directories.
    pub protected_dirs: Vec<String>,
}

/// `GET /admin/local-runner` and the answer of enable and disable.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct LocalRunnerAdminView {
    /// Whether enabling would be accepted right now: every rule and the real doctor pass.
    pub available: bool,
    /// Why not, with stable codes; empty when available.
    pub reasons: Vec<LocalRunnerRefusal>,
    /// Whether the managed local runner is switched on.
    pub enabled: bool,
    /// Where it is in its life.
    pub state: LocalRunnerState,
    /// The last error line, if any; never a secret.
    pub last_error: Option<String>,
    /// The managed profile's name.
    pub profile: String,
    /// Set by enable only: whether the profile became the instance default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_set: Option<bool>,
}

/// `POST /admin/local-runner:enable`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EnableLocalRunner {
    /// Acknowledges that agents will run as the account this server runs as. Required.
    #[serde(default)]
    pub acknowledge: bool,
}

/// A reason the real doctor (or the seam) refuses the managed local runner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct LocalRunnerRefusal {
    /// A stable code (`container_socket_accessible`, `local_runner_unavailable`, ...).
    pub code: String,
    /// A sentence for people.
    pub message: String,
}

/// Why the seam could not do what was asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema, thiserror::Error)]
#[error("{code}: {message}")]
pub struct LocalRunnerError {
    /// A stable code.
    pub code: String,
    /// A sentence for people.
    pub message: String,
}

impl LocalRunnerError {
    /// The error of a build without a managed local runner.
    #[must_use]
    pub fn unavailable() -> Self {
        Self {
            code: "local_runner_unavailable".to_owned(),
            message: "This server cannot run threads on this computer.".to_owned(),
        }
    }
}

/// The managed local runner as Threads sees it: the facts for the enable rules, the real
/// doctor's refusals, and start, stop and state of the supervisor. The server implements it
/// (`wrapt-app`, over the supervisor and the host facts); [`RefusingLocalRunner`] is the
/// default.
#[wrapt_core::contract]
#[async_trait]
pub trait LocalRunnerHost: Send + Sync {
    /// What this machine looks like.
    async fn facts(&self) -> LocalRunnerFacts;
    /// Runs the doctor with exactly the controller's configuration; the refusals, none when it
    /// passes.
    ///
    /// # Errors
    /// The doctor could not run.
    async fn doctor(&self) -> Result<Vec<LocalRunnerRefusal>, LocalRunnerError>;
    /// Starts the supervisor (idempotent while it runs).
    ///
    /// # Errors
    /// The supervisor could not be started.
    async fn start(&self) -> Result<(), LocalRunnerError>;
    /// Stops the supervisor: drains the profile's sandboxes within the bound, then the controller.
    ///
    /// # Errors
    /// The supervisor could not be stopped.
    async fn stop(&self) -> Result<(), LocalRunnerError>;
    /// The current state.
    fn state(&self) -> LocalRunnerStatus;
}

/// The default [`LocalRunnerHost`]: facts say unavailable, the doctor refuses, start and stop
/// error, and the state is off.
#[derive(Debug, Clone, Copy, Default)]
pub struct RefusingLocalRunner;

#[async_trait]
impl LocalRunnerHost for RefusingLocalRunner {
    async fn facts(&self) -> LocalRunnerFacts {
        LocalRunnerFacts::default()
    }
    async fn doctor(&self) -> Result<Vec<LocalRunnerRefusal>, LocalRunnerError> {
        let e = LocalRunnerError::unavailable();
        Ok(vec![LocalRunnerRefusal {
            code: e.code,
            message: e.message,
        }])
    }
    async fn start(&self) -> Result<(), LocalRunnerError> {
        Err(LocalRunnerError::unavailable())
    }
    async fn stop(&self) -> Result<(), LocalRunnerError> {
        Err(LocalRunnerError::unavailable())
    }
    fn state(&self) -> LocalRunnerStatus {
        LocalRunnerStatus::default()
    }
}

#[cfg(test)]
mod local_runner_tests {
    use super::*;

    #[test]
    fn the_wire_names_are_snake_case() {
        let json = serde_json::to_value(LocalRunnerState::Stopping).unwrap();
        assert_eq!(json, serde_json::json!("stopping"));
        let json = serde_json::to_value(ToolchainFacts::Missing {
            detail: "bin/wrapt".into(),
        })
        .unwrap();
        assert_eq!(
            json,
            serde_json::json!({"status": "missing", "detail": "bin/wrapt"})
        );
    }
}
