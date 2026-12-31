//! Paired machines as a home for Wrapt (OV4g2): which paired
//! machines can host Wrapt, the install and its status, the removal, and a request over a
//! pairing's agent channel.
//!
//! Plain types only: the module keeps the link crate out of this contract. Every method is for
//! an administrator or the system; the application checks the step-up.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use wrapt_core::Timestamp;

use crate::RunnerLinkStatus;

/// A confirmed paired runner, and whether Wrapt can move to it (D13).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct HomeMachine {
    /// The pairing id.
    pub pairing: Uuid,
    /// The runner profile's name.
    pub runner: String,
    /// The machine's host name.
    pub hostname: String,
    /// The machine key's `SHA256:` fingerprint, the identity an admin compares.
    pub fingerprint: String,
    /// The address Wrapt dials, when it dials the machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    /// The link to the machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<RunnerLinkStatus>,
    /// Whether the machine can host Wrapt now.
    pub available: bool,
    /// When `available`: the machine's operating system.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    /// When not `available`: why. Wrapt's own reasons are `update_runner`, `not_connected`,
    /// `other_process`, `kind` and `cloud_aws`; otherwise the machine's code (`not_offered`,
    /// `not_linux`, `no_helper`, `image_store`, `compose_missing`, `ports_busy`,
    /// `already_installed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// What the source asks a machine to install.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HomeInstallInput {
    /// The pairing.
    pub pairing: Uuid,
    /// The fingerprint the admin saw and confirmed.
    pub fingerprint_seen: String,
    /// The `relocation.server` row the install is for.
    pub server: Uuid,
    /// The grant's id, chosen by the caller and kept for every send of this request: a UUIDv7
    /// whose timestamp is the grant's `issued_at`, so signing the same input again gives the same
    /// grant (a re-send after a lost answer).
    pub grant: Uuid,
    /// `repository@sha256:<hex>` of the server image.
    pub server_image: String,
    /// The same for the web image.
    pub web_image: String,
    /// The local tag the machine gives both images.
    pub tag: String,
    /// The stack's domain, or an IPv4 literal on a home network.
    pub domain: String,
    /// The files domain, when there is one.
    pub files_domain: Option<String>,
    /// Whether the address is on a home network.
    pub home_network: bool,
    /// The hash of the preset setup code (never the code).
    pub setup_token_sha256: String,
}

/// Where an install is, as the machine reports it. Never carries a secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct HomeInstallStatus {
    /// The install's grant id.
    pub grant: String,
    /// `queued`, `checking`, `pulling`, `starting`, `opening_port`, `ready` or `failed`.
    pub state: String,
    /// For `failed`: the machine's stable code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// One line of words for people.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// How an install request ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HomeInstallOutcome {
    /// The machine accepted the grant.
    Started {
        /// The grant id; the install's id from here on.
        grant: Uuid,
        /// The machine's first status.
        status: HomeInstallStatus,
    },
    /// The machine refused before it started anything; the reservation is already cleared.
    Refused {
        /// The machine's stable code (`ports_busy`, `grant_expired`, ...).
        code: String,
    },
}

/// How a removal request (or a look at it) ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HomeRemoveOutcome {
    /// The machine removed the stack (or had nothing of that install to remove); the
    /// reservation of that server is cleared.
    Removed,
    /// The machine accepted the removal and has not finished it: nothing is cleared. Ask again
    /// with `home_remove_status` and this grant.
    Pending {
        /// The removal grant's id.
        grant: Uuid,
    },
    /// The machine refused or failed the removal (`remove_refused`, `remove_lost`, ...); the
    /// reservation stays.
    Refused {
        /// The machine's stable code.
        code: String,
    },
}

/// A request for the agent of a paired machine, over the pairing's agent channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HomeAgentRequest {
    /// The method.
    pub method: String,
    /// The path and query, starting with `/agent/v1/`.
    pub path: String,
    /// The headers.
    pub headers: Vec<(String, String)>,
    /// The body.
    pub body: Vec<u8>,
}

/// The agent's answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HomeAgentAnswer {
    /// The status code.
    pub status: u16,
    /// The headers.
    pub headers: Vec<(String, String)>,
    /// The body.
    pub body: Vec<u8>,
}

/// A pairing that holds a reservation as Wrapt's home (OV4g3), whatever state the pairing is in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HomeReservation {
    /// The pairing id.
    pub pairing: Uuid,
    /// The runner profile's name.
    pub profile: String,
    /// The `relocation.server` row the reservation was made for.
    pub server: Uuid,
    /// When the machine was reserved.
    pub reserved_at: Timestamp,
    /// The pairing's state: `pending`, `confirmed`, `replaced` or `cancelled`.
    pub state: String,
}

/// A reservation a move leaves behind: the pairing and the server it was made for (OV4g3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeftHome {
    /// The pairing id.
    pub pairing: Uuid,
    /// The `relocation.server` row the reservation was made for.
    pub server: Uuid,
}
