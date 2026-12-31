//! Runner pairing types shared by the core and the admin API (OV4b):
//! a machine is paired as a runner with a one-time code or a one-time token, its key
//! fingerprint is confirmed by an admin with a fresh sign-in, and only then does it receive its
//! account token.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::{Ctx, Timestamp};

use crate::ThreadsError;

/// Where a pairing stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunnerPairingState {
    /// The machine is known; nothing was delivered to it, and an admin has not confirmed it.
    Pending,
    /// An admin confirmed the key fingerprint; the machine receives its account token.
    Confirmed,
    /// An admin cancelled the pairing.
    Cancelled,
    /// A newer pairing of the same machine replaced it.
    Replaced,
}

impl RunnerPairingState {
    /// The stored string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Confirmed => "confirmed",
            Self::Cancelled => "cancelled",
            Self::Replaced => "replaced",
        }
    }

    /// Parses the stored string.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "pending" => Some(Self::Pending),
            "confirmed" => Some(Self::Confirmed),
            "cancelled" => Some(Self::Cancelled),
            "replaced" => Some(Self::Replaced),
            _ => None,
        }
    }
}

/// How the machine was paired.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunnerPairingMethod {
    /// Wrapt dialed the machine with the code it showed.
    Code,
    /// The machine dialed Wrapt with a one-time pairing token.
    Token,
}

impl RunnerPairingMethod {
    /// The stored string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Code => "code",
            Self::Token => "token",
        }
    }

    /// Parses the stored string.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "code" => Some(Self::Code),
            "token" => Some(Self::Token),
            _ => None,
        }
    }
}

/// Who dials the link between Wrapt and a paired runner (OV4c).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunnerLinkDirection {
    /// Wrapt dials the machine's address.
    WraptDials,
    /// The machine dials Wrapt.
    RunnerDials,
}

/// The last known state of the link.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunnerLinkState {
    /// The link is up.
    Connected,
    /// Wrapt has not connected yet, or the runner has not connected since its pairing.
    Waiting,
    /// The two sides share no link version; `update` names the side to update.
    VersionRefused,
    /// The pinned key did not match on one side.
    KeyRefused,
    /// Wrapt could not reach the machine's address.
    Unreachable,
    /// The machine holds another pairing: it was reset or paired again.
    UnknownToMachine,
}

/// The side to update when the two sides share no link version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunnerLinkUpdate {
    /// Update the runner.
    Runner,
    /// Update Wrapt.
    Wrapt,
}

/// The link of a pairing that has one (OV4c). Absent for an OV4b pairing in direct mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RunnerLinkStatus {
    /// Who dials.
    pub direction: RunnerLinkDirection,
    /// The last known state.
    pub state: RunnerLinkState,
    /// When the state last changed.
    pub changed_at: Timestamp,
    /// The address Wrapt dials; only for `wrapt_dials`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    /// The side to update; only for `version_refused`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<RunnerLinkUpdate>,
}

/// One pairing of a machine as a runner. No code, token or account token ever appears.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct RunnerPairing {
    /// The pairing id.
    pub id: Uuid,
    /// Where it stands.
    pub state: RunnerPairingState,
    /// How the machine was paired.
    pub method: RunnerPairingMethod,
    /// The runner profile the pairing creates or adopts.
    pub profile: String,
    /// Whether it adopts an existing profile (that profile's old controller keeps serving it
    /// until the pairing is confirmed).
    pub adopting: bool,
    /// The machine key's OpenSSH SHA-256 fingerprint (`SHA256:<base64>`): the identity an admin
    /// compares with the one the machine shows before confirming.
    pub fingerprint: String,
    /// The machine's host name.
    pub hostname: String,
    /// The address Wrapt dialed (code) or the request came from (token).
    pub address: Option<String>,
    /// The runner kind; `docker` for a paired machine.
    pub kind: String,
    /// The backend the machine reported (`docker:<daemon id>`).
    pub backend_identity: String,
    /// When the pairing was recorded.
    pub created_at: Timestamp,
    /// Who paired the machine (the person who typed the code or created the token).
    #[schema(value_type = Option<String>, format = Uuid)]
    pub created_by: Option<UserId>,
    /// When an admin confirmed the fingerprint.
    pub confirmed_at: Option<Timestamp>,
    /// Who confirmed it.
    #[schema(value_type = Option<String>, format = Uuid)]
    pub confirmed_by: Option<UserId>,
    /// The link to the machine (OV4c); absent for a pairing without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<RunnerLinkStatus>,
}

/// The pairing a runner profile shows: the latest pending or confirmed one. Additive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RunnerPairingSummary {
    /// The pairing id.
    pub id: Uuid,
    /// `pending` or `confirmed`.
    pub state: RunnerPairingState,
    /// The machine key's fingerprint.
    pub fingerprint: String,
    /// The machine's host name.
    pub hostname: String,
    /// When it was confirmed.
    pub confirmed_at: Option<Timestamp>,
    /// The link to the machine (OV4c); absent for a pairing without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<RunnerLinkStatus>,
}

/// `GET /admin/runner-pairings`: pending first, then the last 50.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct RunnerPairingList {
    /// The pairings.
    pub pairings: Vec<RunnerPairing>,
}

/// `POST /admin/runner-pairings`: pair a machine that shows a one-time code.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PairMachineInput {
    /// The machine's address, `host[:port]` (port 8097 by default).
    pub address: String,
    /// The one-time code the machine shows (`XXXXX-XXXXX`; case, spaces and dashes do not
    /// matter). Never stored, logged or audited.
    #[schema(value_type = String, format = Password)]
    pub code: String,
    /// The name of a new runner profile (default: derived from the machine's host name).
    #[serde(default)]
    pub name: Option<String>,
    /// The name of an existing `docker` profile to adopt: the machine takes it over at
    /// confirmation.
    #[serde(default)]
    pub adopt: Option<String>,
}

/// `POST /admin/runner-pairing-tokens`: a one-time token for a server created by the admin.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PairingTokenInput {
    /// The name of a new runner profile (default: derived from the machine's host name).
    #[serde(default)]
    pub name: Option<String>,
    /// The name of an existing `docker` profile to adopt.
    #[serde(default)]
    pub adopt: Option<String>,
}

/// A one-time pairing token and what to paste on the server. Shown once: neither the token nor
/// the rendered block is stored by the idempotency layer, and a retry answers without them.
#[derive(Clone, Serialize, Deserialize, ToSchema)]
pub struct RunnerPairingToken {
    /// `wrpt_pair_<base64url>`, valid for 60 minutes, used once.
    #[schema(value_type = String, format = Password)]
    pub token: String,
    /// When the token stops working.
    pub expires_at: Timestamp,
    /// A `#cloud-config` block for the server's user data: it installs the runner and claims
    /// with the token, which sits only in a `0600` file.
    #[schema(value_type = String, format = Password)]
    pub cloud_init: String,
    /// The command for a server that is already running; the installer asks for the token on
    /// its terminal.
    pub install_command: String,
}

/// `POST /admin/runner-pairing-tokens:helm`: a one-time token for a Kubernetes cluster.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct HelmTokenInput {
    /// The name of the new runner profile; it also names the release and the namespace.
    #[serde(default)]
    pub name: Option<String>,
}

/// A one-time pairing token and the Helm line that installs the runner. Shown once: neither the
/// token nor the line is stored by the idempotency layer. The line never contains the token: the
/// dialog offers it as a file (`wrapt-pairing-token`) the line reads with `--set-file`.
#[derive(Clone, Serialize, Deserialize, ToSchema)]
pub struct RunnerHelmToken {
    /// `wrpt_pair_<base64url>`, valid for 60 minutes, used once.
    #[schema(value_type = String, format = Password)]
    pub token: String,
    /// When the token stops working.
    pub expires_at: Timestamp,
    /// The `helm install` line to run in the folder that holds the token file.
    pub helm_command: String,
    /// The token's id (not the token): the address step of a Wrapt without a stable address
    /// names the join by it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<Uuid>,
}

impl std::fmt::Debug for RunnerHelmToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunnerHelmToken")
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for RunnerPairingToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunnerPairingToken")
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// `GET /admin/runner-pairing-installer`: what the code flow shows for a machine that is not
/// installed yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RunnerPairingInstaller {
    /// The command to run on the machine: it downloads the installer and installs the runner,
    /// which then shows a pairing code. It holds no secret. `null` while the instance has no
    /// runner binary, checksum or thread image configured, so no command can install.
    pub install_command: Option<String>,
}

/// `POST /admin/runner-pairings/{id}:confirm`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ConfirmPairingInput {
    /// The fingerprint the admin compared with the machine's own display; it must equal the
    /// recorded one.
    pub fingerprint: String,
}

/// A machine found on the local network.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DiscoveredMachine {
    /// The machine's host name.
    pub hostname: String,
    /// Its address.
    pub address: String,
    /// Its pairing port.
    pub port: u16,
    /// The first characters of its key fingerprint, to tell machines apart.
    pub fingerprint_hint: String,
}

/// `POST /admin/runner-pairings:discover`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RunnerDiscovery {
    /// The machines that answered within three seconds. A Wrapt that cannot see multicast (in a
    /// container) finds none.
    pub machines: Vec<DiscoveredMachine>,
}

/// The runner pairing admin API (OV4b). Administrators only, never an agent; every change also
/// needs a sign-in from the last 15 minutes.
#[wrapt_core::contract]
#[async_trait]
pub trait ThreadsRunnerPairing: Send + Sync {
    /// Looks for machines advertising `_wrapt-runner._tcp` on the local network (no step-up: it
    /// changes nothing).
    async fn discover_machines(&self, cx: &Ctx) -> Result<RunnerDiscovery, ThreadsError>;
    /// Pairs the machine at `input.address` with the code it shows.
    async fn pair_machine(
        &self,
        cx: &Ctx,
        input: PairMachineInput,
    ) -> Result<RunnerPairing, ThreadsError>;
    /// Creates a one-time pairing token.
    async fn create_pairing_token(
        &self,
        cx: &Ctx,
        input: PairingTokenInput,
    ) -> Result<RunnerPairingToken, ThreadsError>;
    /// Creates a one-time pairing token for a Kubernetes cluster, with the Helm line.
    async fn create_helm_token(
        &self,
        cx: &Ctx,
        input: HelmTokenInput,
    ) -> Result<RunnerHelmToken, ThreadsError>;
    /// The installer command of the code flow (administrators; a plain read: no sign-in check,
    /// no audit, no secret in it).
    async fn pairing_installer(&self, cx: &Ctx) -> Result<RunnerPairingInstaller, ThreadsError>;
    /// Pending pairings first, then the last 50.
    async fn list_pairings(&self, cx: &Ctx) -> Result<RunnerPairingList, ThreadsError>;
    /// Confirms a pending pairing: the fingerprint must be the recorded one. For a new profile
    /// the pairing becomes `confirmed`; for an adoption the profile moves to the machine in the
    /// same transaction. It never enables the profile.
    async fn confirm_pairing(
        &self,
        cx: &Ctx,
        id: Uuid,
        input: ConfirmPairingInput,
    ) -> Result<RunnerPairing, ThreadsError>;
    /// Cancels a pending pairing and revokes its account.
    async fn cancel_pairing(&self, cx: &Ctx, id: Uuid) -> Result<RunnerPairing, ThreadsError>;
}
