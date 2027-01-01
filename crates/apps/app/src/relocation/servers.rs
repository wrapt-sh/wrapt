//! Servers that run Wrapt, created from Settings > Move Wrapt (OV4g, ADR-0125 section 5, plan
//! D1 to D4): the choices with their availability, creating a server (DigitalOcean through the
//! admin's or the company's connection, an AWS quick-create link, a Helm line, an install
//! command), the reconcile job that waits for the server and connects the move, destroy and
//! release.
//!
//! The cloud calls go through the integrations service's `CloudServers` trait (ADR-0002), which
//! checks that the connection is the company's or the caller's own. The server's move key is made
//! here (`wmovekey_…`, a seed), sealed in `relocation.server` and used once by the job; only the
//! hash of its public key reaches the server (user data, stack parameters, the setup file, the
//! one command or the paired-home grant). That hash is published, so it proves nothing: the job
//! proves the key by signing the move's handshake (plan `2026-12-14-move-key-verifier`). The key
//! never appears in a log line, an audit row or an API answer. A row made before the move keys
//! holds a `wsetup_` code, whose SHA-256 the server got; it still connects with that code.

use std::net::IpAddr;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::json;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::FieldError;
use wrapt_core::id::UserId;
use wrapt_integrations_api::{
    CallCtx, CloudChoices, CloudConnection, CloudError, CloudServerStatus, ConnectionId,
    CreateServer,
};
use wrapt_relocation::crypto::{Fingerprint, SetupCode, hex_encode};
use wrapt_relocation::servers::helm::{helm_command, setup_file};
use wrapt_relocation::servers::install::{
    InstallError, ServerInstall, aws_quick_create_link, cloud_init, own_server_command,
};
use wrapt_relocation::servers::store::{Change, InsertError, NewServerRow, ServerRow, Servers};
use wrapt_relocation::source::plus_hours;
use wrapt_relocation_api::{
    AddressKind, AttemptState, FailureReason, ServerProvider, ServerState, Via,
};
use wrapt_threads_api::{HomeMachine, ThreadsError};

use super::source::MoveError;
use crate::Platform;

/// How long a server's setup code is accepted: 72 hours from the request.
pub const TOKEN_HOURS: i64 = 72;
/// A `requested` DigitalOcean server is left alone this long: its create may still be in flight.
const REQUESTED_GRACE: Duration = Duration::from_secs(2 * 60);
/// A `requested` server no provider knows after this long was never created.
const REQUESTED_GIVE_UP: Duration = Duration::from_secs(10 * 60);
/// The provider is asked about a waiting server at most this often.
const PROVIDER_RECHECK: Duration = Duration::from_secs(60);
/// One call to the provider may take this long before the answer is treated as lost.
const CALL_TIMEOUT: Duration = Duration::from_secs(45);
/// How the page words an expired code.
const EXPIRED: &str = "The server's setup code expired. Destroy it and create another.";
const NOT_SET_UP_FILES: &str = "Not set up on this server: the operator still has to say where the Wrapt server files come from.";
const NOT_SET_UP_DO: &str =
    "Not set up on this server: the operator still has to add a DigitalOcean app.";
const NOT_SET_UP_IMAGES: &str = "Not set up on this server: the operator still has to say which Wrapt images a paired machine installs.";
const NO_PAIRED_MACHINE: &str =
    "No machine is paired yet. Add one under Admin, Runners, then come back.";
const NOT_SET_UP_AWS: &str =
    "Not set up on this server: the operator still has to add the AWS template.";
const NOT_SET_UP_AWS_INSTALLER: &str = "Not set up on this server: the operator still has to add a public https address for the AWS server installer.";
/// The EC2 instance type of an AWS server whose request names none: the template's own default
/// (`aws-wrapt.yaml`, `InstanceType`), so the quick-create link passes its `AllowedValues`.
const AWS_DEFAULT_INSTANCE_TYPE: &str = "t3.large";
/// How the page words an instance type that is not one; the example is one the template accepts.
const AWS_INSTANCE_TYPE_INVALID: &str = "Choose an EC2 instance type such as t3.large.";

// ---------------------------------------------------------------------------------------------
// The seams: names and the health check

/// Resolves a host name (the system resolver in production, a fake in tests).
#[async_trait]
pub trait Resolver: Send + Sync {
    /// The addresses `host` resolves to now; empty when it does not resolve.
    async fn resolve(&self, host: &str) -> Vec<IpAddr>;
}

/// The system resolver.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemResolver;

#[async_trait]
impl Resolver for SystemResolver {
    async fn resolve(&self, host: &str) -> Vec<IpAddr> {
        let lookup = tokio::net::lookup_host((host.to_owned(), 443));
        match tokio::time::timeout(Duration::from_secs(10), lookup).await {
            Ok(Ok(found)) => found.map(|a| a.ip()).collect(),
            _ => Vec::new(),
        }
    }
}

/// Asks whether a server answers at its address (`GET <origin>/api/health`).
#[async_trait]
pub trait Probe: Send + Sync {
    /// Whether `origin` answers with a valid certificate; with `any_certificate` (a home network
    /// server, whose certificate has no public chain) any certificate does.
    async fn answers(&self, origin: &str, any_certificate: bool) -> bool;
}

/// The real health check.
#[derive(Debug, Clone, Copy, Default)]
pub struct HttpProbe;

#[async_trait]
impl Probe for HttpProbe {
    async fn answers(&self, origin: &str, any_certificate: bool) -> bool {
        let Ok(client) = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .danger_accept_invalid_certs(any_certificate)
            .build()
        else {
            return false;
        };
        client
            .get(format!("{}/api/health", origin.trim_end_matches('/')))
            .send()
            .await
            .is_ok_and(|r| r.status().is_success())
    }
}

/// The seams of the server job.
#[derive(Clone)]
pub struct ServerHooks {
    /// Name resolution.
    pub resolver: std::sync::Arc<dyn Resolver>,
    /// The health check.
    pub probe: std::sync::Arc<dyn Probe>,
}

impl Default for ServerHooks {
    fn default() -> Self {
        Self {
            resolver: std::sync::Arc::new(SystemResolver),
            probe: std::sync::Arc::new(HttpProbe),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Errors

/// Why a server action was refused.
#[derive(Debug)]
pub enum ServerError {
    /// The choice is not available here (503 `move_server_unavailable`).
    Unavailable(String),
    /// The address cannot be used (422 `move_address_invalid`).
    AddressInvalid(String),
    /// A field is wrong (422).
    Invalid(Vec<FieldError>),
    /// The server is in a state that does not allow this (409 `move_server_state`).
    State(String),
    /// What the admin typed is not a fingerprint (422 `move_fingerprint_invalid`).
    FingerprintInvalid,
    /// The machine is not paired, or its fingerprint is not the one the admin saw (409
    /// `move_paired_fingerprint`).
    PairedFingerprint,
    /// The machine cannot host Wrapt now, with its reason code (409 `move_paired_unavailable`).
    PairedUnavailable(String),
    /// A live server already has the name (409).
    NameTaken,
    /// No such server.
    NotFound,
    /// The cloud provider refused or failed.
    Cloud(CloudError),
    /// The move could not do it.
    Move(MoveError),
    /// Something failed that the admin cannot fix by retrying differently.
    Internal,
}

impl From<CloudError> for ServerError {
    fn from(error: CloudError) -> Self {
        Self::Cloud(error)
    }
}

impl From<MoveError> for ServerError {
    fn from(error: MoveError) -> Self {
        Self::Move(error)
    }
}

impl From<wrapt_relocation::RelocationError> for ServerError {
    fn from(error: wrapt_relocation::RelocationError) -> Self {
        tracing::warn!(%error, "a server action failed");
        Self::Internal
    }
}

impl From<ThreadsError> for ServerError {
    fn from(error: ThreadsError) -> Self {
        match error {
            ThreadsError::FingerprintMismatch => Self::PairedFingerprint,
            other => {
                tracing::warn!(%other, "the paired machines could not be read");
                Self::Internal
            }
        }
    }
}

/// The words for a reason a paired machine cannot be Wrapt's home (the codes of the machine list).
#[must_use]
pub fn paired_reason_words(code: &str) -> &'static str {
    match code {
        "grant_expired" => {
            "The machine did not get the install request in time. Start over and try again."
        }
        "update_runner" => "Update this runner, then try again.",
        "not_connected" => "This machine is not connected right now.",
        "other_process" => "This machine is connected to another Wrapt process.",
        "kind" | "not_linux" | "not_offered" => {
            "Only a Linux machine with Docker can be Wrapt's home: coming later."
        }
        "cloud_aws" => "Coming later.",
        "no_helper" => "Update this runner, then try again.",
        "image_store" => "Its Docker uses the older image store.",
        "compose_missing" => "Docker Compose is missing or too old on this machine.",
        "ports_busy" => "Something already uses port 443 or 80 on this machine.",
        "already_installed" => "Wrapt is already installed on this machine.",
        _ => "This machine cannot be Wrapt's home now.",
    }
}

fn invalid(pointer: &str, message: &str) -> ServerError {
    ServerError::Invalid(vec![FieldError::new(pointer, "invalid", message)])
}

/// The words a failed provider call leaves on a server row and tells the admin.
#[must_use]
pub fn cloud_words(error: &CloudError) -> String {
    match error {
        CloudError::Unconfigured => NOT_SET_UP_DO.to_owned(),
        CloudError::ConnectionMissing => "That cloud account is not connected".to_owned(),
        CloudError::NotYours => "That cloud account belongs to someone else".to_owned(),
        CloudError::NeedsReauth => "The cloud account must be connected again".to_owned(),
        CloudError::Refused { message } => message.clone(),
        CloudError::RateLimited => {
            "The cloud provider is limiting requests; try again in a minute".to_owned()
        }
        CloudError::Unreachable => "The cloud provider could not be reached".to_owned(),
    }
}

/// Whether a failed call leaves the outcome open (the provider may still have acted).
fn is_open(error: &CloudError) -> bool {
    matches!(error, CloudError::Unreachable | CloudError::RateLimited)
}

async fn within<T>(
    call: impl std::future::Future<Output = Result<T, CloudError>>,
) -> Result<T, CloudError> {
    tokio::time::timeout(CALL_TIMEOUT, call)
        .await
        .unwrap_or(Err(CloudError::Unreachable))
}

// ---------------------------------------------------------------------------------------------
// The choices

/// What can be chosen as the place Wrapt goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    /// A DigitalOcean droplet Wrapt creates.
    DigitalOcean,
    /// An AWS stack from a quick-create link.
    Aws,
    /// A Kubernetes cluster, one Helm line.
    Kubernetes,
    /// The admin's own server, one command.
    OwnServer,
    /// A server already set up (the pasted setup link).
    Existing,
    /// A machine already paired as a runner.
    PairedMachine,
    /// A computer: the way back.
    Computer,
}

impl Choice {
    /// Every choice, in the order the page shows them.
    pub const ALL: [Self; 7] = [
        Self::DigitalOcean,
        Self::Aws,
        Self::Kubernetes,
        Self::OwnServer,
        Self::Existing,
        Self::PairedMachine,
        Self::Computer,
    ];

    /// The wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DigitalOcean => "digitalocean",
            Self::Aws => "aws",
            Self::Kubernetes => "kubernetes",
            Self::OwnServer => "own_server",
            Self::Existing => "existing",
            Self::PairedMachine => "paired_machine",
            Self::Computer => "computer",
        }
    }

    /// The choice that creates a server of `provider`.
    #[must_use]
    pub const fn of(provider: ServerProvider) -> Self {
        match provider {
            ServerProvider::DigitalOcean => Self::DigitalOcean,
            ServerProvider::Aws => Self::Aws,
            ServerProvider::Kubernetes => Self::Kubernetes,
            ServerProvider::Own => Self::OwnServer,
            ServerProvider::Paired => Self::PairedMachine,
        }
    }
}

/// One choice with whether it can be used now and why not.
#[derive(Debug, Clone)]
pub struct ChoiceState {
    /// Which.
    pub choice: Choice,
    /// Whether it can be used now.
    pub available: bool,
    /// Why not, in plain words.
    pub reason: Option<String>,
    /// A stable code for the reason.
    pub code: Option<&'static str>,
}

/// A DigitalOcean account the caller may use.
#[derive(Debug, Clone)]
pub struct ConnectionOption {
    /// The connection id.
    pub id: Uuid,
    /// `org` or `user`.
    pub scope: String,
    /// The account's name for people.
    pub label: String,
    /// The connection's state.
    pub state: String,
}

/// What `GET /admin/move/targets` answers.
#[derive(Debug, Clone)]
pub struct TargetOptions {
    /// The choices.
    pub choices: Vec<ChoiceState>,
    /// The DigitalOcean accounts the caller may use, when DigitalOcean is set up here.
    pub digitalocean: Option<Vec<ConnectionOption>>,
    /// This Wrapt answers at an address that is not a loopback address: it runs on a server.
    pub runs_on_server: bool,
}

/// A region.
#[derive(Debug, Clone)]
pub struct Region {
    /// The id.
    pub slug: String,
    /// The name for people.
    pub name: String,
}

/// A size with its price and whether it is the recommended one.
#[derive(Debug, Clone)]
pub struct Size {
    /// The id.
    pub slug: String,
    /// Virtual CPUs.
    pub vcpus: u32,
    /// Memory in megabytes.
    pub memory_mb: u32,
    /// Disk in gigabytes.
    pub disk_gb: u32,
    /// Price per hour in US dollars.
    pub price_hourly: f64,
    /// Price per month in US dollars.
    pub price_monthly: f64,
    /// The regions it is offered in.
    pub regions: Vec<String>,
    /// The smallest size whose disk holds three times what this Wrapt would move.
    pub recommended: bool,
}

/// The regions and sizes of an account.
#[derive(Debug, Clone)]
pub struct DigitalOceanChoices {
    /// The regions.
    pub regions: Vec<Region>,
    /// The sizes with at least 4 GB.
    pub sizes: Vec<Size>,
    /// About how many bytes the move copies (what the recommendation is based on).
    pub estimate_bytes: u64,
}

/// Where the new server's address points: how the admin gave it.
#[derive(Debug, Clone)]
pub struct AddressInput {
    /// `domain` or `home_network`.
    pub kind: AddressKind,
    /// The app's host name.
    pub host: String,
    /// The files host name; `files.<host>` when not given.
    pub files_host: Option<String>,
}

/// Where the new server keeps its database.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatabaseChoice {
    /// PostgreSQL in the cluster.
    Cluster,
    /// The admin's own PostgreSQL.
    External,
}

/// What `POST /admin/move/servers` takes.
#[derive(Debug, Clone)]
pub struct CreateInput {
    /// Where the server comes from.
    pub provider: ServerProvider,
    /// The DigitalOcean connection.
    pub connection: Option<Uuid>,
    /// The region (DigitalOcean, AWS).
    pub region: Option<String>,
    /// The size slug (DigitalOcean).
    pub size: Option<String>,
    /// The EC2 instance type (AWS).
    pub instance_type: Option<String>,
    /// A short name for the server.
    pub name: String,
    /// Its address.
    pub address: AddressInput,
    /// The database (Kubernetes).
    pub database: Option<DatabaseChoice>,
    /// The pairing of the machine (a paired machine).
    pub pairing: Option<Uuid>,
    /// The fingerprint the admin saw (a paired machine).
    pub fingerprint: Option<String>,
}

/// What creating a server gives back: the row, and what the admin needs once.
#[derive(Debug, Clone)]
pub struct Created {
    /// The row.
    pub row: ServerRow,
    /// The AWS quick-create link (it holds the hash of the setup code).
    pub aws_link: Option<String>,
    /// The Helm line.
    pub helm: Option<String>,
    /// The one command for an own server (it holds the hash of the setup code).
    pub install_command: Option<String>,
}

/// A server with what the page shows beside the row.
#[derive(Debug, Clone)]
pub struct ServerData {
    /// The row.
    pub row: ServerRow,
    /// The name of the admin who created it.
    pub created_by: Option<String>,
    /// The cloud account's name, for a DigitalOcean server.
    pub connection_label: Option<String>,
    /// The attempt that connected it, with its state.
    pub attempt: Option<(Uuid, AttemptState)>,
}

fn is_loopback_origin(origin: &str) -> bool {
    match url::Url::parse(origin)
        .ok()
        .and_then(|u| u.host().map(|h| h.to_owned()))
    {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback() || ip.is_unspecified(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback() || ip.is_unspecified(),
        Some(url::Host::Domain(name)) => {
            let name = name.to_ascii_lowercase();
            name == "localhost" || name.ends_with(".localhost")
        }
        None => true,
    }
}

/// A server name for a paired machine: `wrapt-` and the runner's name in lower case.
fn home_name(runner: &str) -> String {
    let slug: String = runner
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let name = format!("wrapt-{}", slug.trim_matches('-'));
    let name: String = name.chars().take(40).collect();
    let name = name.trim_end_matches('-').to_owned();
    if valid_name(&name) {
        name
    } else {
        "wrapt-home".to_owned()
    }
}

fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    name.len() <= 40
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_private() || v4.is_loopback() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

/// A host name as typed: lowercase, no scheme, port, path or spaces.
fn clean_host(text: &str) -> Option<String> {
    let host = text.trim().trim_end_matches('.').to_ascii_lowercase();
    let bad = host.is_empty()
        || host.len() > 253
        || host
            .contains(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '.' || c == ':'));
    (!bad).then_some(host)
}

fn local_name(host: &str) -> bool {
    host.ends_with(".local") || host.ends_with(".home.arpa") || host.ends_with(".lan")
}

fn dns_name(host: &str) -> bool {
    host.contains('.')
        && !host.contains(':')
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
}

/// Checks one host for the address kind. `Ok` is the cleaned host.
fn check_host(text: &str, kind: AddressKind) -> Result<String, String> {
    let Some(host) = clean_host(text) else {
        return Err(
            "Type a host name such as wrapt.example.com, without https:// or a path.".to_owned(),
        );
    };
    if let Ok(ip) = host.parse::<IpAddr>() {
        return match kind {
            AddressKind::HomeNetwork if private_ip(ip) => Ok(host),
            AddressKind::HomeNetwork => Err(
                "A home network address must be a private address of your own network.".to_owned(),
            ),
            AddressKind::Domain => Err(
                "Use a domain name, not an address. A public certificate needs a name.".to_owned(),
            ),
        };
    }
    if !dns_name(&host) {
        return Err(
            "Type a host name such as wrapt.example.com, without https:// or a path.".to_owned(),
        );
    }
    match kind {
        AddressKind::Domain => {
            if host == "localhost" || host.ends_with(".localhost") || local_name(&host) {
                Err("That name only works on your own network. Use your own domain, or choose home network only.".to_owned())
            } else {
                Ok(host)
            }
        }
        AddressKind::HomeNetwork => {
            if local_name(&host) {
                Ok(host)
            } else {
                Err("A home network name ends in .local, .home.arpa or .lan.".to_owned())
            }
        }
    }
}

fn host_of(origin: &str) -> String {
    url::Url::parse(origin)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_default()
}

fn since(now: wrapt_core::time::Timestamp, then: wrapt_core::time::Timestamp) -> Duration {
    Duration::from_micros(u64::try_from(now.as_microsecond() - then.as_microsecond()).unwrap_or(0))
}

/// The hash a new server is armed with for the sealed `code`, as hex: the move key's hash, or the
/// SHA-256 of an earlier row's `wsetup_` code.
pub(super) fn published_hash_hex(code: &str) -> String {
    hex_encode(&SetupCode::parse(code).published_hash())
}

impl Platform {
    /// The server repository of this process.
    #[must_use]
    pub fn move_servers(&self) -> Servers {
        let sealer = self
            .relocation
            .seal_key_required(&self.env_name)
            .map(wrapt_relocation::crypto::Sealer::new)
            .map_err(|e| e.to_string());
        Servers::new(self.db.clone(), self.clock.clone(), sealer)
    }

    fn do_set_up(&self) -> bool {
        self.cloud_servers()
            .providers()
            .iter()
            .any(|p| p.id == "digitalocean")
    }

    fn public_origin(&self) -> String {
        self.identity
            .config()
            .public_origin
            .as_str()
            .trim_end_matches('/')
            .to_owned()
    }

    /// Why `choice` cannot be used now: the stable code and the plain line; `None` when it can.
    #[must_use]
    pub fn move_choice_why_not(&self, choice: Choice) -> Option<(&'static str, String)> {
        let servers = &self.relocation.servers;
        let not_set_up = |text: &str| Some(("not_set_up", text.to_owned()));
        match choice {
            Choice::Existing => None,
            Choice::PairedMachine => servers
                .home_images()
                .is_none()
                .then(|| ("not_set_up", NOT_SET_UP_IMAGES.to_owned())),
            Choice::Computer => is_loopback_origin(&self.public_origin()).then(|| {
                (
                    "runs_here",
                    "Wrapt runs on this computer now. This is the way back from a server."
                        .to_owned(),
                )
            }),
            Choice::DigitalOcean => {
                if servers.cli().is_none() {
                    return not_set_up(NOT_SET_UP_FILES);
                }
                if !self.do_set_up() {
                    return not_set_up(NOT_SET_UP_DO);
                }
                None
            }
            Choice::Aws => {
                if servers.cli().is_none() {
                    return not_set_up(NOT_SET_UP_FILES);
                }
                if servers.aws_template_url.is_none() {
                    return not_set_up(NOT_SET_UP_AWS);
                }
                if servers.installer_url.is_none() {
                    return not_set_up(NOT_SET_UP_AWS_INSTALLER);
                }
                None
            }
            Choice::Kubernetes | Choice::OwnServer => {
                if servers.cli().is_none() {
                    return not_set_up(NOT_SET_UP_FILES);
                }
                None
            }
        }
    }

    fn person(cx: &Ctx) -> CallCtx {
        CallCtx::Person(UserId::from_uuid(cx.principal().user_id.as_uuid()))
    }

    /// The choices and the accounts the caller may use.
    pub async fn move_targets(&self, cx: &Ctx) -> TargetOptions {
        let paired = self.threads_service().home_machine_count(cx).await;
        let choices = Choice::ALL
            .into_iter()
            .map(|choice| match self.move_choice_why_not(choice) {
                None if choice == Choice::PairedMachine
                    && paired.as_ref().is_ok_and(|n| *n == 0) =>
                {
                    ChoiceState {
                        choice,
                        available: false,
                        reason: Some(NO_PAIRED_MACHINE.to_owned()),
                        code: Some("no_paired_machine"),
                    }
                }
                None => ChoiceState {
                    choice,
                    available: true,
                    reason: None,
                    code: None,
                },
                Some((code, text)) => ChoiceState {
                    choice,
                    available: false,
                    reason: Some(text),
                    code: Some(code),
                },
            })
            .collect();
        let digitalocean = if self.do_set_up() {
            let found = within(
                self.cloud_servers()
                    .usable(&Self::person(cx), "digitalocean"),
            )
            .await
            .unwrap_or_default();
            Some(
                found
                    .into_iter()
                    .map(|c| ConnectionOption {
                        id: c.id.as_uuid(),
                        scope: c.scope.as_str().to_owned(),
                        label: c.label,
                        state: c.state.as_str().to_owned(),
                    })
                    .collect(),
            )
        } else {
            None
        };
        TargetOptions {
            choices,
            digitalocean,
            runs_on_server: !is_loopback_origin(&self.public_origin()),
        }
    }

    /// The confirmed paired machines, each asked live whether it can host Wrapt.
    ///
    /// # Errors
    /// [`ServerError::Internal`] when the list cannot be read.
    pub async fn move_paired_machines(&self, cx: &Ctx) -> Result<Vec<HomeMachine>, ServerError> {
        Ok(self.threads_service().home_machines(cx).await?)
    }

    /// The regions and sizes of a DigitalOcean account, the smallest size that fits marked.
    ///
    /// # Errors
    /// [`ServerError::Unavailable`], the provider's refusals.
    pub async fn move_do_choices(
        &self,
        cx: &Ctx,
        connection: Uuid,
    ) -> Result<DigitalOceanChoices, ServerError> {
        if let Some((_, why)) = self.move_choice_why_not(Choice::DigitalOcean) {
            return Err(ServerError::Unavailable(why));
        }
        let who = Self::person(cx);
        let cloud = self.cloud_servers();
        let conn = ConnectionId::from_uuid(connection);
        within(cloud.may_use(&who, conn)).await?;
        let choices = within(cloud.choices(&who, conn)).await?;
        let estimate = self
            .estimate(cx)
            .await
            .map(|e| e.total_bytes)
            .unwrap_or_default();
        Ok(shape_choices(choices, estimate))
    }

    // ------------------------------------------------------------------ create

    /// Creates a server for Wrapt, or the link, line or command to create it.
    ///
    /// # Errors
    /// [`ServerError`] for every refusal; a refused provider call also leaves a `failed` row.
    pub async fn move_server_create(
        &self,
        cx: &Ctx,
        input: CreateInput,
    ) -> Result<Created, ServerError> {
        let choice = Choice::of(input.provider);
        if let Some((_, why)) = self.move_choice_why_not(choice) {
            return Err(ServerError::Unavailable(why));
        }
        self.plugins_are_sound().await?;
        if input.provider == ServerProvider::Paired {
            return self.paired_create(cx, input).await;
        }
        if !valid_name(&input.name) {
            return Err(invalid(
                "/name",
                "Use lowercase letters, digits and dashes, starting with a letter, up to 40 characters.",
            ));
        }
        let (host, files_host, kind) = self.address_of(&input)?;
        let mut install = self.install_of(&input, &host, &files_host, kind)?;
        let servers = self.move_servers();
        let by = cx.principal().user_id.as_uuid();
        let id = Uuid::now_v7();
        let now = cx.now();
        let mut row = NewServerRow {
            id,
            provider: input.provider,
            name: input.name.clone(),
            region: None,
            size: None,
            price_hourly: None,
            address: format!("https://{host}"),
            files_address: format!("https://{files_host}"),
            address_kind: kind,
            connection_id: None,
            connection_scope: None,
            code_expires_at: plus_hours(now, TOKEN_HOURS),
            tag: format!("wrapt-home-{id}"),
            created_by: by,
            pairing: None,
        };
        match input.provider {
            ServerProvider::DigitalOcean => {
                let (region, size, price, connection, scope) =
                    self.check_digitalocean(cx, &input).await?;
                install.region.clone_from(&region);
                row.region = Some(region);
                row.size = Some(size);
                row.price_hourly = Some(price);
                row.connection_id = Some(connection);
                row.connection_scope = Some(scope);
            }
            ServerProvider::Aws => {
                let region = input.region.clone().unwrap_or_default();
                if !valid_aws_region(&region) {
                    return Err(invalid(
                        "/region",
                        "Choose an AWS region such as us-east-1.",
                    ));
                }
                row.region = Some(region);
                row.size = Some(install.instance_type.clone());
            }
            ServerProvider::Kubernetes | ServerProvider::Own | ServerProvider::Paired => {}
        }
        let code = SetupCode::new_move_key().map_err(|_| ServerError::Internal)?;
        install.setup_token_sha256 = hex_encode(&code.published_hash());
        servers
            .insert(&row, code.text())
            .await
            .map_err(|e| match e {
                InsertError::NameTaken => ServerError::NameTaken,
                InsertError::PairingTaken => ServerError::Internal,
                InsertError::Other(error) => error.into(),
            })?;
        drop(code);
        self.move_audit(
            "move.server_created",
            json!({
                "server": id.to_string(),
                "provider": input.provider.as_str(),
                "name": input.name,
                "host": host,
                "region": row.region,
                "size": row.size,
                "price_hourly": row.price_hourly,
            }),
        )
        .await;
        let mut created = Created {
            row: servers.get(id).await?.ok_or(ServerError::Internal)?,
            aws_link: None,
            helm: None,
            install_command: None,
        };
        match input.provider {
            ServerProvider::DigitalOcean => {
                self.digitalocean_create(cx, &servers, &row, &install)
                    .await?;
            }
            ServerProvider::Aws => {
                let template = self
                    .relocation
                    .servers
                    .aws_template_url
                    .clone()
                    .unwrap_or_default();
                let link = aws_quick_create_link(&install, &template).map_err(|error| {
                    ServerError::Unavailable(
                        match error {
                            InstallError::InstallerUrl => NOT_SET_UP_AWS_INSTALLER,
                            InstallError::TemplateUrl => NOT_SET_UP_AWS,
                        }
                        .to_owned(),
                    )
                })?;
                created.aws_link = Some(link.to_string());
            }
            ServerProvider::Kubernetes => {
                let mut line = helm_command(&install);
                if input.database == Some(DatabaseChoice::External) {
                    // The chart reads the database from the admin's Secret `wrapt-database`
                    // (keys `url` and `migrator-url`); it asks for `database.url` otherwise.
                    line.push_str(
                        " --set database.mode=external --set database.existingSecret=wrapt-database",
                    );
                }
                created.helm = Some(line);
            }
            ServerProvider::Own => {
                created.install_command = Some(own_server_command(&install));
            }
            ServerProvider::Paired => return Err(ServerError::Internal),
        }
        created.row = servers.get(id).await?.ok_or(ServerError::Internal)?;
        Ok(created)
    }

    /// A server on a paired machine: checked in order (the images are pinned, the machine is
    /// listed with the fingerprint the admin saw, it can host Wrapt now), then recorded
    /// `requested` with the sealed setup code. Nothing is installed here; the driver does it.
    async fn paired_create(&self, cx: &Ctx, input: CreateInput) -> Result<Created, ServerError> {
        let Some((server_image, web_image)) = self.relocation.servers.home_images() else {
            return Err(ServerError::Unavailable(NOT_SET_UP_IMAGES.to_owned()));
        };
        let (Some(pairing), Some(seen)) = (input.pairing, input.fingerprint.as_deref()) else {
            return Err(invalid(
                "/pairing",
                "Choose the machine and the fingerprint you checked.",
            ));
        };
        let machines = self.threads_service().home_machines(cx).await?;
        let machine = machines
            .iter()
            .find(|m| m.pairing == pairing && m.fingerprint == seen)
            .ok_or(ServerError::PairedFingerprint)?;
        if !machine.available {
            return Err(ServerError::PairedUnavailable(
                machine.reason.clone().unwrap_or_default(),
            ));
        }
        let (host, files_host, kind) = self.address_of(&input)?;
        let name = if input.name.trim().is_empty() {
            home_name(&machine.runner)
        } else {
            input.name.clone()
        };
        if !valid_name(&name) {
            return Err(invalid(
                "/name",
                "Use lowercase letters, digits and dashes, starting with a letter, up to 40 characters.",
            ));
        }
        let servers = self.move_servers();
        let id = Uuid::now_v7();
        let row = NewServerRow {
            id,
            provider: ServerProvider::Paired,
            name: name.clone(),
            region: None,
            size: None,
            price_hourly: None,
            address: format!("https://{host}"),
            files_address: format!("https://{files_host}"),
            address_kind: kind,
            connection_id: None,
            connection_scope: None,
            code_expires_at: plus_hours(cx.now(), TOKEN_HOURS),
            tag: format!("wrapt-home-{id}"),
            created_by: cx.principal().user_id.as_uuid(),
            pairing: Some(pairing),
        };
        let code = SetupCode::new_move_key().map_err(|_| ServerError::Internal)?;
        if let Err(e) = servers.insert(&row, code.text()).await {
            return Err(match e {
                InsertError::NameTaken => ServerError::NameTaken,
                InsertError::PairingTaken => {
                    let removing = matches!(
                        servers.paired_live_state(pairing).await,
                        Ok(Some(ServerState::Destroying))
                    );
                    ServerError::State(
                        if removing {
                            "Wrapt is still being removed from this machine. Try again in a minute."
                        } else {
                            "Wrapt is already being installed on this machine, or already runs there. Start over with that server first."
                        }
                        .to_owned(),
                    )
                }
                InsertError::Other(error) => error.into(),
            });
        }
        drop(code);
        self.move_audit(
            "move.server_created",
            json!({
                "server": id.to_string(),
                "provider": ServerProvider::Paired.as_str(),
                "name": name,
                "host": host,
                "pairing": pairing.to_string(),
                "server_image": server_image.reference(),
                "web_image": web_image.reference(),
            }),
        )
        .await;
        Ok(Created {
            row: servers.get(id).await?.ok_or(ServerError::Internal)?,
            aws_link: None,
            helm: None,
            install_command: None,
        })
    }

    fn address_of(
        &self,
        input: &CreateInput,
    ) -> Result<(String, String, AddressKind), ServerError> {
        let kind = input.address.kind;
        if kind == AddressKind::HomeNetwork
            && !matches!(input.provider, ServerProvider::Own | ServerProvider::Paired)
        {
            return Err(ServerError::AddressInvalid(
                "Home network only works with your own server or a paired machine.".to_owned(),
            ));
        }
        let host = check_host(&input.address.host, kind).map_err(ServerError::AddressInvalid)?;
        let files_host = match &input.address.files_host {
            Some(files) if !files.trim().is_empty() => {
                check_host(files, kind).map_err(ServerError::AddressInvalid)?
            }
            _ if host.parse::<IpAddr>().is_ok() => {
                return Err(ServerError::AddressInvalid(
                    "Give a name for the files address too, such as files.wrapt.local.".to_owned(),
                ));
            }
            _ => ServerInstall::default_files_domain(&host),
        };
        if files_host == host {
            return Err(ServerError::AddressInvalid(
                "The files address must differ from the app's address.".to_owned(),
            ));
        }
        Ok((host, files_host, kind))
    }

    fn install_of(
        &self,
        input: &CreateInput,
        host: &str,
        files_host: &str,
        kind: AddressKind,
    ) -> Result<ServerInstall, ServerError> {
        let servers = &self.relocation.servers;
        let (cli_url, cli_sha256) = servers
            .cli()
            .map(|(u, s)| (u.to_owned(), s.to_owned()))
            .ok_or_else(|| ServerError::Unavailable(NOT_SET_UP_FILES.to_owned()))?;
        let instance_type = input
            .instance_type
            .clone()
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| AWS_DEFAULT_INSTANCE_TYPE.to_owned());
        if input.provider == ServerProvider::Aws && !valid_instance_type(&instance_type) {
            return Err(invalid("/instance_type", AWS_INSTANCE_TYPE_INVALID));
        }
        Ok(ServerInstall {
            name: input.name.clone(),
            domain: host.to_owned(),
            files_domain: files_host.to_owned(),
            setup_token_sha256: String::new(),
            cli_url,
            cli_sha256,
            installer_url: servers.installer_url.clone(),
            installer_sha256: servers.installer_sha256.clone(),
            image: servers.image.clone(),
            home_network: kind == AddressKind::HomeNetwork,
            source_origin: self.public_origin(),
            region: input.region.clone().unwrap_or_default(),
            instance_type,
        })
    }

    /// The account, region and size of a DigitalOcean request, checked before anything is
    /// recorded: `(region, size, hourly price, connection, scope)`.
    async fn check_digitalocean(
        &self,
        cx: &Ctx,
        input: &CreateInput,
    ) -> Result<(String, String, f64, Uuid, String), ServerError> {
        let Some(connection) = input.connection else {
            return Err(invalid(
                "/connection",
                "Choose the DigitalOcean account to use.",
            ));
        };
        let who = Self::person(cx);
        let cloud = self.cloud_servers();
        let conn = ConnectionId::from_uuid(connection);
        within(cloud.may_use(&who, conn)).await?;
        let usable = within(cloud.usable(&who, "digitalocean")).await?;
        let scope = usable
            .iter()
            .find(|c| c.id == conn)
            .map(|c| c.scope.as_str().to_owned())
            .ok_or(CloudError::ConnectionMissing)?;
        let choices = within(cloud.choices(&who, conn)).await?;
        let region = input.region.clone().unwrap_or_default();
        if !choices.regions.iter().any(|r| r.slug == region) {
            return Err(invalid("/region", "Choose one of the regions offered."));
        }
        let Some(size) = input
            .size
            .as_deref()
            .and_then(|slug| choices.sizes.iter().find(|s| s.slug == slug))
            .filter(|s| s.memory_mb >= MIN_MEMORY_MB)
        else {
            return Err(invalid("/size", "Choose one of the sizes offered."));
        };
        if !size.regions.contains(&region) {
            return Err(invalid("/size", "That size is not offered in this region."));
        }
        Ok((
            region,
            size.slug.clone(),
            size.price_hourly,
            connection,
            scope,
        ))
    }

    /// The provider call after the row is recorded: the droplet with the cloud-init block as user
    /// data. A refusal fails the row with the provider's words; an unanswered call is looked up
    /// by its tag, and left to the job when even that is not answered.
    async fn digitalocean_create(
        &self,
        cx: &Ctx,
        servers: &Servers,
        row: &NewServerRow,
        install: &ServerInstall,
    ) -> Result<(), ServerError> {
        let (Some(region), Some(size), Some(connection)) =
            (row.region.clone(), row.size.clone(), row.connection_id)
        else {
            return Err(ServerError::Internal);
        };
        let who = Self::person(cx);
        let cloud = self.cloud_servers();
        let conn = ConnectionId::from_uuid(connection);
        let request = CreateServer::new(
            &row.name,
            region,
            size,
            cloud_init(install),
            vec![row.tag.clone(), "wrapt-home".to_owned()],
        );
        let outcome = within(cloud.create(&who, conn, request)).await;
        let found = match outcome {
            Ok(created) => Some(created),
            Err(error) if is_open(&error) => {
                // The provider may or may not have acted: look for the droplet by its tag.
                match within(cloud.find_by_tag(&who, conn, &row.tag)).await {
                    Ok(Some(found)) => Some(found),
                    Ok(None) => {
                        self.fail_server(
                            servers,
                            row.id,
                            &[ServerState::Requested],
                            &cloud_words(&error),
                        )
                        .await;
                        return Err(error.into());
                    }
                    Err(_) => {
                        tracing::warn!(server = %row.id, "the provider did not answer the create; the job will look for it");
                        return Ok(());
                    }
                }
            }
            Err(error) => {
                self.fail_server(
                    servers,
                    row.id,
                    &[ServerState::Requested],
                    &cloud_words(&error),
                )
                .await;
                return Err(error.into());
            }
        };
        if let Some(found) = found {
            servers
                .set_state(
                    row.id,
                    &[ServerState::Requested],
                    ServerState::Creating,
                    &Change {
                        provider_ref: Some(&found.provider_ref),
                        public_ipv4: found.public_ipv4.as_deref(),
                        error: Some(""),
                        ..Change::default()
                    },
                )
                .await?;
        }
        Ok(())
    }

    /// Fails a server: the row moves to `failed` with `words`, the sealed code is forgotten and
    /// the failure is audited. A row that moved on meanwhile is left alone.
    pub(super) async fn fail_server(
        &self,
        servers: &Servers,
        id: Uuid,
        from: &[ServerState],
        words: &str,
    ) -> bool {
        let moved = servers
            .set_state(
                id,
                from,
                ServerState::Failed,
                &Change {
                    error: Some(words),
                    clear_token: true,
                    ..Change::default()
                },
            )
            .await
            .unwrap_or(false);
        if moved {
            self.move_audit(
                "move.server_create_failed",
                json!({"server": id.to_string(), "reason": words}),
            )
            .await;
        }
        moved
    }

    // ------------------------------------------------------------------ read

    /// One server with its names.
    ///
    /// # Errors
    /// [`ServerError::NotFound`].
    pub async fn move_server_get(&self, cx: &Ctx, id: Uuid) -> Result<ServerData, ServerError> {
        let servers = self.move_servers();
        let row = servers.get(id).await?.ok_or(ServerError::NotFound)?;
        let created_by = match row.created_by {
            Some(by) => self
                .identity
                .user(UserId::from_uuid(by))
                .await
                .ok()
                .flatten()
                .map(|u| u.display_name),
            None => None,
        };
        let connection_label = match row.connection_id {
            Some(conn) => within(
                self.cloud_servers()
                    .usable(&Self::person(cx), "digitalocean"),
            )
            .await
            .ok()
            .and_then(|list| list.into_iter().find(|c| c.id.as_uuid() == conn))
            .map(|c: CloudConnection| c.label),
            None => None,
        };
        let attempt = servers.attempt_of(id).await?;
        Ok(ServerData {
            row,
            created_by,
            connection_label,
            attempt,
        })
    }

    // ------------------------------------------------------------------ destroy and release

    /// The state rule of destroy and release: allowed while no move is started for the server (no
    /// attempt, a `draft` attempt, or a cancelled one).
    async fn settle_attempt(&self, servers: &Servers, id: Uuid) -> Result<(), ServerError> {
        const MOVE_USES_SERVER: &str = "A move is using this server. Cancel the move first; once Wrapt has moved here the server is Wrapt itself and can no longer be destroyed from this page.";
        match servers.attempt_of(id).await? {
            None | Some((_, AttemptState::Cancelled)) => Ok(()),
            Some((_, AttemptState::Draft)) => {
                // The draft holds the target connected: release it, and the draft is cancelled.
                // Start may have advanced the draft since it was read: a failed cancel stops
                // here, and only a cancelled attempt (terminal, so Start cannot revive it) lets
                // destroy and release go on.
                if let Err(error) = self.move_cancel(true).await {
                    tracing::warn!(?error, "the draft move could not be cancelled");
                    return Err(ServerError::State(MOVE_USES_SERVER.to_owned()));
                }
                match servers.attempt_of(id).await? {
                    None | Some((_, AttemptState::Cancelled)) => Ok(()),
                    Some(_) => Err(ServerError::State(MOVE_USES_SERVER.to_owned())),
                }
            }
            Some(_) => Err(ServerError::State(MOVE_USES_SERVER.to_owned())),
        }
    }

    /// Destroys a DigitalOcean server at the provider.
    ///
    /// # Errors
    /// [`ServerError::State`] while a move uses the server or for another provider.
    pub async fn move_server_destroy(&self, cx: &Ctx, id: Uuid) -> Result<ServerRow, ServerError> {
        let servers = self.move_servers();
        let row = servers.get(id).await?.ok_or(ServerError::NotFound)?;
        if row.provider != ServerProvider::DigitalOcean {
            return Err(ServerError::State(
                "Wrapt only destroys DigitalOcean servers it created. Delete this one where you created it, then release it here.".to_owned(),
            ));
        }
        if matches!(
            row.state,
            ServerState::Destroying | ServerState::Destroyed | ServerState::Released
        ) {
            return Err(ServerError::State(
                "This server is already gone.".to_owned(),
            ));
        }
        let who = Self::person(cx);
        let cloud = self.cloud_servers();
        if let Some(connection) = row.connection_id {
            within(cloud.may_use(&who, ConnectionId::from_uuid(connection))).await?;
        }
        self.settle_attempt(&servers, id).await?;
        let previous = row.state;
        let was = [previous];
        if !servers
            .set_state(id, &was, ServerState::Destroying, &Change::default())
            .await?
        {
            return Err(ServerError::State(
                "The server just changed; try again.".to_owned(),
            ));
        }
        let result = self.destroy_at_provider(&who, &row).await;
        match result {
            Ok(()) => {
                servers
                    .set_state(
                        id,
                        &[ServerState::Destroying],
                        ServerState::Destroyed,
                        &Change {
                            error: Some(""),
                            clear_token: true,
                            ..Change::default()
                        },
                    )
                    .await?;
                self.move_audit(
                    "move.server_destroyed",
                    json!({"server": id.to_string(), "provider": row.provider.as_str(), "name": row.name}),
                )
                .await;
            }
            Err(error) => {
                servers
                    .set_state(id, &[ServerState::Destroying], previous, &Change::default())
                    .await?;
                return Err(error.into());
            }
        }
        servers.get(id).await?.ok_or(ServerError::NotFound)
    }

    async fn destroy_at_provider(&self, who: &CallCtx, row: &ServerRow) -> Result<(), CloudError> {
        let Some(connection) = row.connection_id else {
            return Ok(());
        };
        let cloud = self.cloud_servers();
        let conn = ConnectionId::from_uuid(connection);
        let provider_ref = match &row.provider_ref {
            Some(r) => Some(r.clone()),
            // The create answer was lost: the droplet may exist all the same.
            None => within(cloud.find_by_tag(who, conn, &row.tag))
                .await?
                .map(|r| r.provider_ref),
        };
        match provider_ref {
            Some(r) => within(cloud.destroy(who, conn, &r)).await,
            None => Ok(()),
        }
    }

    /// Forgets a server: Wrapt stops tracking it and nothing happens at the provider.
    ///
    /// # Errors
    /// [`ServerError::State`] while a move uses the server.
    pub async fn move_server_release(&self, id: Uuid) -> Result<ServerRow, ServerError> {
        let servers = self.move_servers();
        let row = servers.get(id).await?.ok_or(ServerError::NotFound)?;
        if matches!(row.state, ServerState::Destroyed | ServerState::Released) {
            return Err(ServerError::State(
                "This server is already gone.".to_owned(),
            ));
        }
        if row.provider == ServerProvider::Paired && row.state == ServerState::Destroying {
            // The machine is removing Wrapt, or the driver has yet to ask it to; the driver
            // finishes the row when the machine says so.
            return Ok(row);
        }
        self.settle_attempt(&servers, id).await?;
        if let Some(deferred) = self.paired_defer_removal(&servers, &row).await? {
            return Ok(deferred);
        }
        let pending = self.paired_take_back(&row).await?;
        let from = [row.state];
        if let (Some(grant), true) = (pending, row.state != ServerState::Failed) {
            // The machine accepted the removal and has not finished it: the row waits as
            // `destroying`, and the driver releases it once the machine says it is done.
            if !servers
                .set_state(
                    id,
                    &from,
                    ServerState::Destroying,
                    &Change {
                        error: Some(""),
                        clear_token: true,
                        remove_grant: Some(grant),
                        ..Change::default()
                    },
                )
                .await?
            {
                return Err(ServerError::State(
                    "The server just changed; try again.".to_owned(),
                ));
            }
            return servers.get(id).await?.ok_or(ServerError::NotFound);
        }
        if !servers
            .set_state(
                id,
                &from,
                ServerState::Released,
                &Change {
                    error: Some(""),
                    clear_token: true,
                    remove_grant: pending,
                    ..Change::default()
                },
            )
            .await?
        {
            return Err(ServerError::State(
                "The server just changed; try again.".to_owned(),
            ));
        }
        self.move_audit(
            "move.server_released",
            json!({"server": id.to_string(), "provider": row.provider.as_str(), "name": row.name}),
        )
        .await;
        servers.get(id).await?.ok_or(ServerError::NotFound)
    }

    /// "Start over" on a paired row whose machine is connected through another process: this
    /// process cannot send the removal, so the row waits as `destroying` with no `remove_grant`
    /// and the driver (the process with the channel) sends it. `None`: not this case.
    async fn paired_defer_removal(
        &self,
        servers: &Servers,
        row: &ServerRow,
    ) -> Result<Option<ServerRow>, ServerError> {
        let (ServerProvider::Paired, Some(_), Some(pairing)) =
            (row.provider, row.grant, row.pairing)
        else {
            return Ok(None);
        };
        if row.state == ServerState::Failed {
            return Ok(None);
        }
        let threads = self.threads_service();
        if threads.home_channel_here(pairing) {
            return Ok(None);
        }
        let cx = Ctx::system("relocation.paired", self.clock.clone());
        if !matches!(threads.home_link_elsewhere(&cx, pairing).await, Ok(true)) {
            return Ok(None);
        }
        if !servers
            .set_state(
                row.id,
                &[row.state],
                ServerState::Destroying,
                &Change {
                    error: Some(""),
                    clear_token: true,
                    ..Change::default()
                },
            )
            .await?
        {
            return Err(ServerError::State(
                "The server just changed; try again.".to_owned(),
            ));
        }
        Ok(Some(
            servers.get(row.id).await?.ok_or(ServerError::NotFound)?,
        ))
    }

    /// "Start over" on a paired row that reached the machine: the stack is taken back first (the
    /// move was not committed, or `settle_attempt` has refused). `Ok(None)`: nothing is left to
    /// wait for. `Ok(Some(grant))`: the machine accepted the removal and has not finished it.
    /// A refusal keeps the row, except for a failed row (it can always be let go; the machine
    /// keeps its protection until a removal succeeds).
    async fn paired_take_back(&self, row: &ServerRow) -> Result<Option<Uuid>, ServerError> {
        use wrapt_threads_api::HomeRemoveOutcome;
        let (ServerProvider::Paired, Some(grant), Some(pairing)) =
            (row.provider, row.grant, row.pairing)
        else {
            return Ok(None);
        };
        // A failed row already asked for the removal; asking again is best effort.
        let strict = row.state != ServerState::Failed;
        let cx = Ctx::system("relocation.paired", self.clock.clone());
        match self
            .threads_service()
            .home_remove(&cx, pairing, row.id, grant)
            .await
        {
            Ok(HomeRemoveOutcome::Removed) => Ok(None),
            Ok(HomeRemoveOutcome::Pending { grant }) => Ok(Some(grant)),
            Ok(HomeRemoveOutcome::Refused { code }) if strict => Err(ServerError::State(format!(
                "The machine would not remove Wrapt ({code}). Try again, or remove it on the machine."
            ))),
            Err(_) if strict => Err(ServerError::State(
                "This machine is not connected right now, so Wrapt cannot be taken off it. Try again when it is."
                    .to_owned(),
            )),
            _ => Ok(None),
        }
    }

    // ------------------------------------------------------------------ the reconcile job

    /// Settles the servers that are not finished, once. Returns how many rows changed, and
    /// whether any row is still unsettled (the job runs again soon).
    ///
    /// # Errors
    /// [`ServerError::Internal`] when the rows cannot be read.
    pub async fn move_servers_reconcile(&self) -> Result<(usize, bool), ServerError> {
        let servers = self.move_servers();
        let rows = servers.unsettled().await?;
        let mut changed = 0;
        for row in &rows {
            match self.server_step(&servers, row).await {
                Ok(true) => changed += 1,
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(server = %row.id, ?error, "a server could not be settled");
                }
            }
        }
        let open = !servers.unsettled().await?.is_empty();
        Ok((changed, open))
    }

    async fn server_step(&self, servers: &Servers, row: &ServerRow) -> Result<bool, ServerError> {
        let now = self.clock.now();
        if now.as_microsecond() >= row.code_expires_at.as_microsecond() {
            return Ok(self
                .fail_server(
                    servers,
                    row.id,
                    &[
                        ServerState::Requested,
                        ServerState::Creating,
                        ServerState::Installing,
                        ServerState::WaitingDns,
                        ServerState::WaitingTls,
                        ServerState::Answering,
                    ],
                    EXPIRED,
                )
                .await);
        }
        if row.provider == ServerProvider::Paired {
            // The driver of paired rows works on them (it holds the machine's agent channel).
            return Ok(false);
        }
        let digitalocean = row.provider == ServerProvider::DigitalOcean;
        if digitalocean
            && matches!(
                row.state,
                ServerState::Installing | ServerState::WaitingDns | ServerState::WaitingTls
            )
            && self.droplet_gone(servers, row).await?
        {
            return Ok(true);
        }
        match row.state {
            ServerState::Requested if digitalocean => self.step_requested(servers, row).await,
            ServerState::Requested => Ok(servers
                .set_state(
                    row.id,
                    &[ServerState::Requested],
                    ServerState::WaitingTls,
                    &Change::default(),
                )
                .await?),
            ServerState::Creating => self.step_creating(servers, row).await,
            ServerState::Installing | ServerState::WaitingDns if digitalocean => {
                self.step_dns(servers, row).await
            }
            ServerState::WaitingTls => self.step_tls(servers, row).await,
            ServerState::Answering => self.step_answering(servers, row).await,
            _ => Ok(false),
        }
    }

    fn system(&self, row: &ServerRow) -> Option<(CallCtx, ConnectionId)> {
        let conn = ConnectionId::from_uuid(row.connection_id?);
        Some((CallCtx::System { connection: conn }, conn))
    }

    async fn step_requested(
        &self,
        servers: &Servers,
        row: &ServerRow,
    ) -> Result<bool, ServerError> {
        let age = since(self.clock.now(), row.created_at);
        if age < REQUESTED_GRACE {
            return Ok(false);
        }
        let Some((who, conn)) = self.system(row) else {
            return Ok(false);
        };
        match within(self.cloud_servers().find_by_tag(&who, conn, &row.tag)).await {
            Ok(Some(found)) => Ok(servers
                .set_state(
                    row.id,
                    &[ServerState::Requested],
                    ServerState::Creating,
                    &Change {
                        provider_ref: Some(&found.provider_ref),
                        public_ipv4: found.public_ipv4.as_deref(),
                        error: Some(""),
                        ..Change::default()
                    },
                )
                .await?),
            Ok(None) if age >= REQUESTED_GIVE_UP => Ok(self
                .fail_server(
                    servers,
                    row.id,
                    &[ServerState::Requested],
                    "DigitalOcean did not create the server.",
                )
                .await),
            Ok(None) => Ok(false),
            Err(error) => self.note_error(servers, row, &error).await,
        }
    }

    async fn step_creating(&self, servers: &Servers, row: &ServerRow) -> Result<bool, ServerError> {
        let (Some((who, conn)), Some(provider_ref)) = (self.system(row), row.provider_ref.clone())
        else {
            return Ok(false);
        };
        match within(self.cloud_servers().get(&who, conn, &provider_ref)).await {
            Ok(Some(found))
                if found.status == CloudServerStatus::Active && found.public_ipv4.is_some() =>
            {
                Ok(servers
                    .set_state(
                        row.id,
                        &[ServerState::Creating],
                        ServerState::Installing,
                        &Change {
                            public_ipv4: found.public_ipv4.as_deref(),
                            error: Some(""),
                            checked: true,
                            ..Change::default()
                        },
                    )
                    .await?)
            }
            Ok(Some(found)) => {
                servers
                    .note(
                        row.id,
                        &Change {
                            public_ipv4: found.public_ipv4.as_deref(),
                            ..Change::default()
                        },
                    )
                    .await?;
                Ok(false)
            }
            Ok(None) => Ok(servers
                .set_state(
                    row.id,
                    &[ServerState::Creating],
                    ServerState::Gone,
                    &Change {
                        error: Some("The server was deleted at DigitalOcean."),
                        clear_token: true,
                        ..Change::default()
                    },
                )
                .await?),
            Err(error) => self.note_error(servers, row, &error).await,
        }
    }

    /// A passing failure (unreachable, rate limited) is retried at the next tick without a trace;
    /// one an admin can act on (the account must be connected again) is said on the row.
    async fn note_error(
        &self,
        servers: &Servers,
        row: &ServerRow,
        error: &CloudError,
    ) -> Result<bool, ServerError> {
        if is_open(error) {
            return Ok(false);
        }
        servers
            .note(
                row.id,
                &Change {
                    error: Some(&cloud_words(error)),
                    ..Change::default()
                },
            )
            .await?;
        Ok(false)
    }

    /// Looks at the droplet now and then while the server waits: a droplet deleted outside Wrapt
    /// makes the row `gone`. Returns whether it did.
    async fn droplet_gone(&self, servers: &Servers, row: &ServerRow) -> Result<bool, ServerError> {
        let now = self.clock.now();
        if row
            .last_checked_at
            .is_some_and(|at| since(now, at) < PROVIDER_RECHECK)
        {
            return Ok(false);
        }
        let (Some((who, conn)), Some(provider_ref)) = (self.system(row), row.provider_ref.clone())
        else {
            return Ok(false);
        };
        match within(self.cloud_servers().get(&who, conn, &provider_ref)).await {
            Ok(Some(_)) => {
                servers
                    .note(
                        row.id,
                        &Change {
                            checked: true,
                            ..Change::default()
                        },
                    )
                    .await?;
                Ok(false)
            }
            Ok(None) => Ok(servers
                .set_state(
                    row.id,
                    &[row.state],
                    ServerState::Gone,
                    &Change {
                        error: Some("The server was deleted at DigitalOcean."),
                        clear_token: true,
                        checked: true,
                        ..Change::default()
                    },
                )
                .await?),
            Err(_) => Ok(false),
        }
    }

    /// Both names must resolve to the droplet's address.
    async fn step_dns(&self, servers: &Servers, row: &ServerRow) -> Result<bool, ServerError> {
        let Some(want) = row
            .public_ipv4
            .as_deref()
            .and_then(|ip| ip.parse::<IpAddr>().ok())
        else {
            return Ok(false);
        };
        let resolver = &self.move_hooks.servers.resolver;
        let mut wrong = Vec::new();
        for host in [host_of(&row.address), host_of(&row.files_address)] {
            let found = resolver.resolve(&host).await;
            if !found.contains(&want) {
                wrong.push(if found.is_empty() {
                    format!("{host} does not point anywhere yet")
                } else {
                    let ips: Vec<String> = found.iter().map(ToString::to_string).collect();
                    format!("{host} points to {}", ips.join(", "))
                });
            }
        }
        if wrong.is_empty() {
            return Ok(servers
                .set_state(
                    row.id,
                    &[ServerState::Installing, ServerState::WaitingDns],
                    ServerState::WaitingTls,
                    &Change {
                        error: Some(""),
                        ..Change::default()
                    },
                )
                .await?);
        }
        let note = format!("{}; both should point to {want}", wrong.join("; "));
        if row.state == ServerState::Installing {
            return Ok(servers
                .set_state(
                    row.id,
                    &[ServerState::Installing],
                    ServerState::WaitingDns,
                    &Change {
                        error: Some(&note),
                        ..Change::default()
                    },
                )
                .await?);
        }
        if row.error.as_deref() != Some(note.as_str()) {
            servers
                .note(
                    row.id,
                    &Change {
                        error: Some(&note),
                        ..Change::default()
                    },
                )
                .await?;
        }
        Ok(false)
    }

    /// Waits until `https://<name>/api/health` answers with a valid certificate (any certificate
    /// for a home network server).
    pub(super) async fn step_tls(
        &self,
        servers: &Servers,
        row: &ServerRow,
    ) -> Result<bool, ServerError> {
        let any = row.address_kind == AddressKind::HomeNetwork;
        if !self
            .move_hooks
            .servers
            .probe
            .answers(&row.address, any)
            .await
        {
            return Ok(false);
        }
        Ok(servers
            .set_state(
                row.id,
                &[ServerState::WaitingTls],
                ServerState::Answering,
                &Change {
                    error: Some(""),
                    ..Change::default()
                },
            )
            .await?)
    }

    /// The server answers: connect the move with the link built here from the sealed code. An
    /// own server on the home network waits for the admin to type its fingerprint instead
    /// ([`move_server_connect`](Self::move_server_connect), ADR-0125 R1).
    pub(super) async fn step_answering(
        &self,
        servers: &Servers,
        row: &ServerRow,
    ) -> Result<bool, ServerError> {
        if fingerprint_connects(row) {
            if row.error.as_deref() != Some(TYPE_FINGERPRINT) {
                servers
                    .note(
                        row.id,
                        &Change {
                            error: Some(TYPE_FINGERPRINT),
                            ..Change::default()
                        },
                    )
                    .await?;
            }
            return Ok(false);
        }
        let Some(code) = servers.open_token(row.id).await? else {
            return Ok(self.code_gone(servers, row.id).await);
        };
        let via = if row.provider == ServerProvider::Paired {
            // The bundle travels over the machine's runner link, never over HTTPS (OV4g2 D5).
            Via::Link
        } else if row.address_kind == AddressKind::HomeNetwork {
            Via::HomeNetwork
        } else {
            Via::Https
        };
        let by = row.created_by.unwrap_or_else(|| {
            Ctx::system("relocation.servers", self.clock.clone())
                .principal()
                .user_id
                .as_uuid()
        });
        let result = self
            .move_connect_target(by, row.address.clone(), code, via, Some(row.id))
            .await;
        match result {
            // The draft's transaction moved the row to `connected`.
            Ok(_) => Ok(true),
            Err(MoveError::Conflict { reason, detail }) => {
                self.after_connect_refusal(servers, row, &reason, &detail)
                    .await
            }
            Err(_) => Ok(false),
        }
    }

    async fn code_gone(&self, servers: &Servers, id: Uuid) -> bool {
        self.fail_server(
            servers,
            id,
            &[ServerState::Answering],
            "The setup code is gone. Destroy the server and create another.",
        )
        .await
    }

    /// What a refused connect does to the row, for the job and for `:connect` alike. Whether it
    /// changed the row.
    async fn after_connect_refusal(
        &self,
        servers: &Servers,
        row: &ServerRow,
        reason: &str,
        detail: &str,
    ) -> Result<bool, ServerError> {
        match reason {
            // A passing failure: the server stopped answering; ask again from the top.
            "target_unreachable" => Ok(servers
                .set_state(
                    row.id,
                    &[ServerState::Answering],
                    ServerState::WaitingTls,
                    &Change::default(),
                )
                .await?),
            "attempt_exists" => {
                let note = "Another move is being prepared. Cancel it to connect this server.";
                self.note_server(servers, row, note).await?;
                Ok(false)
            }
            // Nothing is wrong with the new server: it waits until the plugins here can move. What
            // a plugin said stays in the row, which administrators see, and out of the audit log.
            FailureReason::PLUGINS => {
                self.note_server(servers, row, detail).await?;
                Ok(false)
            }
            // Nothing was sent and the row stays as it is: the admin may type again, update the
            // server, or the row already moved on (released, failed, expired).
            "seal_key_missing"
            | "fingerprint_mismatch"
            | "fingerprint_unavailable"
            | "fingerprint_needed"
            | "server_changed" => Ok(false),
            _ => Ok(self
                .fail_server(servers, row.id, &[ServerState::Answering], detail)
                .await),
        }
    }

    /// Says on the page what the server waits for.
    async fn note_server(
        &self,
        servers: &Servers,
        row: &ServerRow,
        note: &str,
    ) -> Result<(), ServerError> {
        if row.error.as_deref() == Some(note) {
            return Ok(());
        }
        let change = Change {
            error: Some(note),
            ..Change::default()
        };
        servers.note(row.id, &change).await?;
        Ok(())
    }

    /// Connects an own server on the home network with the fingerprint the admin typed (`POST
    /// /admin/move/servers/{id}:connect`, plan 2026-12-18-move-home-fingerprint D4). One connect
    /// runs at a time for a row (a five-minute lease); the draft, the fingerprint and the row's
    /// `connected` state are written in one transaction.
    ///
    /// # Errors
    /// [`ServerError::FingerprintInvalid`] for a text that is not a fingerprint;
    /// [`ServerError::NotFound`]; [`ServerError::State`] for another kind of server, a server
    /// that is not answering, one that changed meanwhile, or a connect already running;
    /// [`ServerError::Move`] with the connect's refusal (`fingerprint_mismatch`,
    /// `fingerprint_unavailable`, `target_unreachable`, `target_older`, ...).
    pub async fn move_server_connect(
        &self,
        cx: &Ctx,
        id: Uuid,
        typed: &str,
    ) -> Result<(), ServerError> {
        let expect = Fingerprint::parse(typed).ok_or(ServerError::FingerprintInvalid)?;
        let user = cx.principal().user_id.as_uuid();
        // The connect runs on a task of its own, so a request cut off by its deadline or by a
        // client that went away never drops it between the new server's claim and the draft (or
        // the release) that follows. The caller still gets its outcome.
        let this = self.clone();
        tokio::spawn(async move { this.connect_with_fingerprint(user, id, expect).await })
            .await
            .map_err(|_| ServerError::Internal)?
    }

    /// The body of [`Self::move_server_connect`], on its own task.
    async fn connect_with_fingerprint(
        &self,
        user: Uuid,
        id: Uuid,
        expect: Fingerprint,
    ) -> Result<(), ServerError> {
        let servers = self.move_servers();
        let row = servers.get(id).await?.ok_or(ServerError::NotFound)?;
        if !fingerprint_connects(&row) {
            return Err(ServerError::State(
                "Only your own server on the home network is connected with a fingerprint."
                    .to_owned(),
            ));
        }
        if row.state != ServerState::Answering {
            return Err(ServerError::State(
                "This server is not waiting to be connected.".to_owned(),
            ));
        }
        let now = self.clock.now();
        let lease = i64::try_from(CONNECT_LEASE.as_micros()).unwrap_or(i64::MAX);
        let until = wrapt_core::Timestamp::from_microsecond(now.as_microsecond() + lease)
            .map_err(|_| ServerError::Internal)?;
        if !servers.lease_connect(id, until).await? {
            return Err(ServerError::State(
                "Wrapt is already connecting this server. Try again in a few minutes.".to_owned(),
            ));
        }
        let Some(code) = servers.open_token(id).await? else {
            self.code_gone(&servers, id).await;
            return Err(ServerError::State(
                "The setup code is gone. Start over and run the new command.".to_owned(),
            ));
        };
        let result = self
            .move_connect_code(
                user,
                row.address.clone(),
                &SetupCode::parse(&code),
                Via::HomeNetwork,
                Some(id),
                Some(expect),
            )
            .await;
        match result {
            Ok(_) => Ok(()),
            Err(MoveError::Conflict { reason, detail }) => {
                self.after_connect_refusal(&servers, &row, &reason, &detail)
                    .await?;
                // A refusal that left the row `answering` gives the lease back.
                servers.end_connect(id).await?;
                if reason == "server_changed" {
                    return Err(ServerError::State(detail));
                }
                Err(ServerError::Move(MoveError::Conflict { reason, detail }))
            }
            Err(other) => {
                servers.end_connect(id).await?;
                Err(ServerError::Move(other))
            }
        }
    }
}

/// How long one `:connect` holds its row: `hello` and `claim`, 60 seconds each at most.
const CONNECT_LEASE: Duration = Duration::from_secs(300);

/// What an own home-network server in `answering` waits for.
const TYPE_FINGERPRINT: &str = "Type the fingerprint the new server printed.";

/// Whether `row` is connected by the admin with a fingerprint rather than by the job: an own
/// server on the home network (ADR-0125 R1). A paired machine goes over its runner link.
fn fingerprint_connects(row: &ServerRow) -> bool {
    row.provider == ServerProvider::Own && row.address_kind == AddressKind::HomeNetwork
}

/// The smallest memory a server for Wrapt has: 4 GB.
const MIN_MEMORY_MB: u32 = 4096;

fn valid_aws_region(region: &str) -> bool {
    let parts: Vec<&str> = region.split('-').collect();
    parts.len() >= 3
        && parts.iter().all(|p| {
            !p.is_empty()
                && p.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        })
        && parts
            .last()
            .is_some_and(|p| p.chars().all(|c| c.is_ascii_digit()))
}

fn valid_instance_type(text: &str) -> bool {
    text.split_once('.').is_some_and(|(family, size)| {
        !family.is_empty()
            && !size.is_empty()
            && family
                .chars()
                .chain(size.chars())
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    })
}

/// The regions, the sizes with at least 4 GB and the smallest of them whose disk holds three
/// times `estimate_bytes` marked recommended.
fn shape_choices(choices: CloudChoices, estimate_bytes: u64) -> DigitalOceanChoices {
    let need = estimate_bytes.saturating_mul(3);
    let mut sizes: Vec<Size> = choices
        .sizes
        .into_iter()
        .filter(|s| s.memory_mb >= MIN_MEMORY_MB)
        .map(|s| Size {
            slug: s.slug,
            vcpus: s.vcpus,
            memory_mb: s.memory_mb,
            disk_gb: s.disk_gb,
            price_hourly: s.price_hourly,
            price_monthly: s.price_monthly,
            regions: s.regions,
            recommended: false,
        })
        .collect();
    let fits = |s: &Size| u64::from(s.disk_gb).saturating_mul(1_000_000_000) >= need;
    let best = sizes
        .iter()
        .enumerate()
        .filter(|(_, s)| fits(s))
        .min_by(|(_, a), (_, b)| {
            a.disk_gb
                .cmp(&b.disk_gb)
                .then(a.price_hourly.total_cmp(&b.price_hourly))
        })
        .map(|(i, _)| i);
    if let Some(i) = best {
        sizes[i].recommended = true;
    }
    DigitalOceanChoices {
        regions: choices
            .regions
            .into_iter()
            .map(|r| Region {
                slug: r.slug,
                name: r.name,
            })
            .collect(),
        sizes,
        estimate_bytes,
    }
}

/// The content of the setup file the Kubernetes line reads: the hash and a newline. Only while
/// the row is not settled.
///
/// # Errors
/// [`ServerError::State`] for a server that is settled, [`ServerError::NotFound`] for another
/// provider's.
pub async fn setup_file_of(platform: &Platform, id: Uuid) -> Result<String, ServerError> {
    let servers = platform.move_servers();
    let row = servers.get(id).await?.ok_or(ServerError::NotFound)?;
    if row.provider != ServerProvider::Kubernetes {
        return Err(ServerError::NotFound);
    }
    if !row.state.is_unsettled() {
        return Err(ServerError::State(
            "This server is already set up, so its setup file is gone.".to_owned(),
        ));
    }
    let code = servers
        .open_token(id)
        .await?
        .ok_or_else(|| ServerError::State("This server's setup file is gone.".to_owned()))?;
    let install = ServerInstall {
        name: row.name.clone(),
        domain: host_of(&row.address),
        files_domain: host_of(&row.files_address),
        setup_token_sha256: published_hash_hex(&code),
        cli_url: String::new(),
        cli_sha256: String::new(),
        installer_url: None,
        installer_sha256: None,
        image: None,
        home_network: false,
        source_origin: String::new(),
        region: String::new(),
        instance_type: String::new(),
    };
    Ok(setup_file(&install))
}

/// The job: every minute, and while a server is unsettled it settles again every 15 seconds for
/// the rest of the minute.
pub mod job {
    use std::sync::Arc;
    use std::time::Duration;

    use futures_core::future::BoxFuture;
    use serde_json::json;
    use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};

    use crate::Platform;

    /// The kind of the job.
    pub const KIND: &str = "relocation.move_servers";

    /// How often a waiting server is looked at.
    const TICK: Duration = Duration::from_secs(15);
    /// How long one run keeps looking before the next scheduled run takes over.
    const RUN: Duration = Duration::from_secs(50);

    struct Handler(Platform);

    impl JobHandler for Handler {
        fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
            Box::pin(async move {
                let started = std::time::Instant::now();
                loop {
                    let outcome = tokio::select! {
                        biased;
                        () = job.cancelled().cancelled() => return Err(JobError::Cancelled),
                        outcome = self.0.move_servers_reconcile() => outcome,
                    };
                    match outcome {
                        Ok((_, true)) if started.elapsed() + TICK < RUN => {
                            tokio::select! {
                                biased;
                                () = job.cancelled().cancelled() => return Err(JobError::Cancelled),
                                () = tokio::time::sleep(TICK) => {}
                            }
                        }
                        Ok(_) => return Ok(()),
                        Err(_) => {
                            return Err(JobError::retryable("the move servers are unavailable"));
                        }
                    }
                }
            })
        }
    }

    /// The job's kind and handler.
    #[must_use]
    pub fn job(platform: &Platform) -> (JobSpec, Arc<dyn JobHandler>) {
        (
            JobSpec {
                kind: KIND,
                queue: "maintenance",
                max_attempts: 3,
                timeout: Duration::from_secs(5 * 60),
                critical: false,
            },
            Arc::new(Handler(platform.clone())),
        )
    }

    /// Every minute.
    #[must_use]
    pub fn schedule() -> StaticSchedule {
        StaticSchedule {
            name: KIND,
            cron: "* * * * *",
            timezone: "UTC",
            kind: KIND,
            args: json!({}),
            queue: None,
            misfire: Misfire::Skip,
            overlap: Overlap::Skip,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_norway::Value;
    use wrapt_relocation::servers::install::AWS_TEMPLATE;

    use super::{AWS_DEFAULT_INSTANCE_TYPE, AWS_INSTANCE_TYPE_INVALID, valid_instance_type};

    /// The `InstanceType` values the AWS template accepts, and its own default.
    fn template_instance_types() -> (Vec<String>, String) {
        let doc: Value = serde_norway::from_str(AWS_TEMPLATE).expect("the template is YAML");
        let param = &doc["Parameters"]["InstanceType"];
        let allowed = param["AllowedValues"]
            .as_sequence()
            .expect("InstanceType has AllowedValues")
            .iter()
            .map(|v| v.as_str().expect("a string").to_owned())
            .collect();
        let default = param["Default"].as_str().expect("a default").to_owned();
        (allowed, default)
    }

    /// ADR-0130 finding 4: a request without an instance type, and the example the refusal gives,
    /// are both types the template accepts, so the quick-create link never fails on them.
    #[test]
    fn the_default_and_the_example_instance_type_are_ones_the_aws_template_accepts() {
        let (allowed, default) = template_instance_types();
        assert!(
            allowed.iter().any(|t| t == AWS_DEFAULT_INSTANCE_TYPE),
            "the default {AWS_DEFAULT_INSTANCE_TYPE} is not in the template's {allowed:?}"
        );
        assert_eq!(
            AWS_DEFAULT_INSTANCE_TYPE, default,
            "the template's own default"
        );
        let example = AWS_INSTANCE_TYPE_INVALID
            .trim_end_matches('.')
            .rsplit(' ')
            .next()
            .unwrap();
        assert!(
            allowed.iter().any(|t| t == example),
            "the message's example {example} is not in the template's {allowed:?}"
        );
        for t in &allowed {
            assert!(valid_instance_type(t), "{t}");
        }
    }
}
