//! Cloud servers an admin creates from Admin > Runners (OV4d): the
//! choices in "Add a machine", the DigitalOcean regions and sizes, and the servers Wrapt created.
//! Administrators only, never an agent; every change also needs a sign-in from the last 15
//! minutes.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};

use crate::{RunnerPairingState, ThreadsError};

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_false(value: &bool) -> bool {
    !*value
}

/// The cloud providers a server can be created at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum ServerProvider {
    /// A droplet created through DigitalOcean's API.
    #[serde(rename = "digitalocean")]
    DigitalOcean,
    /// A stack the admin creates from a filled-in CloudFormation link.
    Aws,
}

impl ServerProvider {
    /// The stored string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DigitalOcean => "digitalocean",
            Self::Aws => "aws",
        }
    }

    /// The provider stored as `value`.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "digitalocean" => Some(Self::DigitalOcean),
            "aws" => Some(Self::Aws),
            _ => None,
        }
    }
}

/// Where a server is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ServerState {
    /// Recorded; the provider has not answered yet.
    Requested,
    /// The provider is creating it.
    Creating,
    /// Running.
    Running,
    /// Deleted at the provider by someone else.
    Gone,
    /// It could not be created.
    Failed,
    /// Being destroyed.
    Destroying,
    /// Destroyed at the provider.
    Destroyed,
    /// Left to its owner (AWS: the stack is deleted in AWS).
    Released,
}

impl ServerState {
    /// The stored string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Requested => "requested",
            Self::Creating => "creating",
            Self::Running => "running",
            Self::Gone => "gone",
            Self::Failed => "failed",
            Self::Destroying => "destroying",
            Self::Destroyed => "destroyed",
            Self::Released => "released",
        }
    }

    /// The state stored as `value`.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "requested" => Self::Requested,
            "creating" => Self::Creating,
            "running" => Self::Running,
            "gone" => Self::Gone,
            "failed" => Self::Failed,
            "destroying" => Self::Destroying,
            "destroyed" => Self::Destroyed,
            "released" => Self::Released,
            _ => return None,
        })
    }
}

/// One of the five ways to add a machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AddMachineChoice {
    /// A machine the admin controls (the pairing code or the install command).
    Machine,
    /// Wrapt creates a DigitalOcean droplet.
    #[serde(rename = "digitalocean")]
    DigitalOcean,
    /// Wrapt opens a CloudFormation quick-create link.
    Aws,
    /// The cloud-init block for any other provider's user-data box.
    OtherProvider,
    /// The Helm line for a Kubernetes cluster.
    Kubernetes,
}

/// One choice and whether it can be used now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AddMachineOption {
    /// Which choice.
    pub choice: AddMachineChoice,
    /// Whether a request for it would be accepted now.
    pub available: bool,
    /// When unavailable: one plain line saying why, for people.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// When unavailable: the stable string of the reason (`stable_address_needed`,
    /// `not_set_up`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

/// A DigitalOcean account the caller may create servers with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CloudConnectionOption {
    /// The connection id.
    pub id: Uuid,
    /// `org` (the company's account) or `user` (the caller's own).
    pub scope: String,
    /// The account's name for people.
    pub label: String,
    /// `active`, `needs_reauth` and so on.
    pub state: String,
}

/// The DigitalOcean part of the options.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DigitalOceanOptions {
    /// The accounts the caller may use: the company's, and the caller's own.
    pub connections: Vec<CloudConnectionOption>,
}

/// `GET /admin/runner-servers/options`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RunnerServerOptions {
    /// Whether Wrapt has an address a new server can dial.
    pub stable_address: bool,
    /// The five choices, in the order of the dialog.
    pub choices: Vec<AddMachineOption>,
    /// The DigitalOcean accounts; absent while DigitalOcean is not set up on this server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digitalocean: Option<DigitalOceanOptions>,
}

/// A DigitalOcean region.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DigitalOceanRegion {
    /// The provider's id (`fra1`).
    pub slug: String,
    /// The name for people.
    pub name: String,
}

/// A DigitalOcean size that can run a runner.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct DigitalOceanSize {
    /// The provider's id (`s-2vcpu-4gb`).
    pub slug: String,
    /// Virtual CPUs.
    pub vcpus: u32,
    /// Memory in megabytes.
    pub memory_mb: u32,
    /// Disk in gigabytes.
    pub disk_gb: u32,
    /// Price per hour, in US dollars.
    pub price_hourly: f64,
    /// Price per month, in US dollars.
    pub price_monthly: f64,
    /// The regions it is offered in.
    pub regions: Vec<String>,
}

/// `GET /admin/runner-servers/digitalocean/choices`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct DigitalOceanChoices {
    /// The regions.
    pub regions: Vec<DigitalOceanRegion>,
    /// The sizes with at least 2 vCPUs and 4 GB.
    pub sizes: Vec<DigitalOceanSize>,
}

/// `POST /admin/runner-servers`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateRunnerServer {
    /// The provider.
    pub provider: ServerProvider,
    /// The cloud account (DigitalOcean).
    #[serde(default)]
    pub connection: Option<Uuid>,
    /// The name of the runner profile the server will serve.
    pub name: String,
    /// The region slug.
    pub region: String,
    /// The size slug (DigitalOcean).
    #[serde(default)]
    pub size: Option<String>,
    /// The instance type (AWS).
    #[serde(default)]
    pub instance_type: Option<String>,
    /// A temporary runner (OV5c): created the same way, shown with its idle time and cost, and
    /// removed by an admin. Nothing in Wrapt removes it.
    #[serde(default)]
    pub burst: bool,
}

/// The cloud account a server was created with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RunnerServerConnection {
    /// `org` or `user`.
    pub scope: String,
    /// The account's name for people; absent when the connection is gone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// For a user connection: whose it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_name: Option<String>,
}

/// Where the server's machine is in its pairing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RunnerServerPairing {
    /// The pairing's state.
    pub state: RunnerPairingState,
    /// The key fingerprint to compare with the machine's own display.
    pub fingerprint: String,
}

/// A filled-in CloudFormation quick-create link. It carries the one-time pairing token as a
/// parameter, so it is shown once and never printed in a log.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AwsLink(pub String);

impl std::fmt::Debug for AwsLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AwsLink(..)")
    }
}

/// What the cost figure of a temporary runner means.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CostState {
    /// The server exists: the figure grows with the clock.
    Growing,
    /// The server stopped existing: the figure is the estimate for its whole life.
    Final,
    /// An admin released it to delete it themselves: the figure stops at the release, and
    /// charges continue until they do.
    AtLeast,
}

/// Busy or idle, and the estimated cost, of a temporary runner (OV5c). Counts and times only:
/// never a thread's key, title or owner.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ServerUsage {
    /// The server's clock when this was read; durations are measured against it.
    pub as_of: Timestamp,
    /// Threads holding work on the server's profiles; absent until it is running and paired.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub busy_threads: Option<u32>,
    /// Since when no work was seen; present only when `busy_threads` is 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_since: Option<Timestamp>,
    /// Estimated cost so far in US dollars: the listed hourly price times the hours it existed.
    /// Absent when the price is not known or nothing was created at the provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_so_far: Option<f64>,
    /// What the figure means; present with `cost_so_far`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_state: Option<CostState>,
    /// The hourly price the estimate uses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price_hourly: Option<f64>,
}

/// A server Wrapt created.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct RunnerServer {
    /// The server id.
    pub id: Uuid,
    /// The provider.
    pub provider: ServerProvider,
    /// The name (the runner profile it serves).
    pub name: String,
    /// The region.
    pub region: String,
    /// The size or instance type.
    pub size: String,
    /// Price per hour in US dollars, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price_hourly: Option<f64>,
    /// Where it is in its life.
    pub state: ServerState,
    /// Its public address, once it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_ipv4: Option<String>,
    /// Why it failed, or what is wrong with it, in plain words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The cloud account it was created with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<RunnerServerConnection>,
    /// Its machine's pairing, once the machine claimed its token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pairing: Option<RunnerServerPairing>,
    /// The runner profiles it serves.
    pub profiles: Vec<String>,
    /// When it was requested.
    pub created_at: Timestamp,
    /// Who requested it, by name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
    /// When it was destroyed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destroyed_at: Option<Timestamp>,
    /// Who destroyed it, by name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destroyed_by: Option<String>,
    /// For AWS: where to find the stack in the CloudFormation console, and to delete it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack_url: Option<String>,
    /// A temporary runner (OV5c). Absent for a permanent server.
    #[serde(default, skip_serializing_if = "is_false")]
    pub burst: bool,
    /// For a temporary runner: how busy it is and what it has cost so far.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<ServerUsage>,
    /// For AWS, in the answer that creates the server only: the quick-create link to open. It
    /// holds the one-time pairing token: `Cache-Control: no-store`, and the idempotency layer
    /// does not keep it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>, format = Password)]
    pub aws_link: Option<AwsLink>,
    /// For a server created for a Wrapt-dials join (Wrapt on a computer without a stable
    /// address): the address Wrapt dials and how it is going.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub join: Option<crate::RunnerJoin>,
    /// The one port the server's firewall opens (DigitalOcean on such a Wrapt).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub firewall_port: Option<u16>,
}

/// `GET /admin/runner-servers`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct RunnerServerList {
    /// The servers not destroyed or released first, then the 50 most recent others.
    pub servers: Vec<RunnerServer>,
}

/// The server a runner profile runs on. Additive on `RunnerProfile`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RunnerServerRef {
    /// The server id.
    pub id: Uuid,
    /// The provider.
    pub provider: ServerProvider,
    /// Where it is in its life.
    pub state: ServerState,
    /// A temporary runner (OV5c).
    #[serde(default, skip_serializing_if = "is_false")]
    pub burst: bool,
}

/// How a server is destroyed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DestroyMode {
    /// Wrapt deletes the server at the provider with the account it was created with.
    Provider,
    /// The admin deletes the server at the provider; always the mode for AWS.
    Manual,
}

/// `POST /admin/runner-servers/{id}:destroy`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DestroyRunnerServer {
    /// Who deletes the server at the provider.
    pub mode: DestroyMode,
}

/// What a thread's work on a server's profile is, for the destroy dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RemainingKind {
    /// The thread is not finished (running, paused or waiting); its owner ends it first.
    Active,
    /// A finished thread's kept workspace or snapshot: a purge releases it.
    Kept,
    /// Being purged: the control plane has not yet released it.
    Purging,
    /// Under legal hold: it can never be purged by this action and blocks destroying.
    Held,
}

/// One thread's work still held on a profile of the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RemainingWork {
    /// The thread's key (`TH-12`).
    pub thread: String,
    /// The thread's title.
    pub title: String,
    /// Who owns the thread, by name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// What kind of work it is.
    pub kind: RemainingKind,
    /// What it holds: `machine`, `workspace`, `snapshot`.
    pub holds: Vec<String>,
}

/// Work the caller may not open: counted, never described.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct HiddenWork {
    /// What kind of work it is.
    pub kind: RemainingKind,
    /// How many threads.
    pub count: u32,
}

/// What remains on one profile the server serves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ProfileWork {
    /// The runner profile.
    pub name: String,
    /// The threads the caller may open, with what each holds.
    pub remaining: Vec<RemainingWork>,
    /// The threads the caller may not open, counted by kind. They still block destroying.
    pub hidden: Vec<HiddenWork>,
}

/// `GET /admin/runner-servers/{id}/destroy-check`: whether the server can be destroyed, and what
/// remains on the profiles it serves when it cannot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ServerDestroyCheck {
    /// True only when nothing remains on any served profile.
    pub allowed: bool,
    /// Every profile the server serves.
    pub profiles: Vec<ProfileWork>,
    /// How many kept workspaces and snapshots of finished threads a purge by the caller would
    /// release.
    pub purgeable: u32,
}

/// The cloud server admin API (OV4d).
#[wrapt_core::contract]
#[async_trait]
pub trait ThreadsRunnerServers: Send + Sync {
    /// The choices in "Add a machine" and the DigitalOcean accounts the caller may use.
    async fn server_options(&self, cx: &Ctx) -> Result<RunnerServerOptions, ThreadsError>;
    /// The regions and sizes an account offers.
    async fn digitalocean_choices(
        &self,
        cx: &Ctx,
        connection: Uuid,
    ) -> Result<DigitalOceanChoices, ThreadsError>;
    /// Creates a server (administrators, with a recent sign-in).
    async fn create_server(
        &self,
        cx: &Ctx,
        input: CreateRunnerServer,
    ) -> Result<RunnerServer, ThreadsError>;
    /// The servers.
    async fn list_servers(&self, cx: &Ctx) -> Result<RunnerServerList, ThreadsError>;
    /// One server.
    async fn get_server(&self, cx: &Ctx, id: Uuid) -> Result<RunnerServer, ThreadsError>;
    /// What remains on the profiles a server serves (administrators). Threads the caller may not
    /// open are counted, never described.
    async fn destroy_check(&self, cx: &Ctx, id: Uuid) -> Result<ServerDestroyCheck, ThreadsError>;
    /// Releases the kept work of finished threads on a server's profiles that the caller may
    /// open and that is not under legal hold (administrators, with a recent sign-in).
    async fn purge_server(&self, cx: &Ctx, id: Uuid) -> Result<ServerDestroyCheck, ThreadsError>;
    /// Destroys a server when nothing remains on it (administrators, with a recent sign-in):
    /// retires every profile it serves, then deletes it at the provider (`provider` mode) or
    /// leaves that to the admin (`manual`). `server_in_use` carries the check.
    async fn destroy_server(
        &self,
        cx: &Ctx,
        id: Uuid,
        input: DestroyRunnerServer,
    ) -> Result<RunnerServer, ThreadsError>;
}
