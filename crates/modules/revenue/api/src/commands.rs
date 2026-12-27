//! Commands of the admin service. Skeletons for the groups that implement them.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::Timestamp;

/// Connects a Stripe account through an existing integrations connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateSource {
    /// The integrations connection that holds the restricted key.
    pub connection_id: Uuid,
    /// The short key (`quince`, `toucan`); defaults to the account name.
    #[serde(default)]
    pub key: Option<String>,
    /// The label shown in the UI.
    #[serde(default)]
    pub label: Option<String>,
    /// The project the source belongs to (slug or id; ADR-0112). The query parameter `project`
    /// wins. Absent: the caller's only project, or the first project while isolation is off.
    /// With isolation on the Stripe account must be bound to the project.
    #[serde(default)]
    pub project: Option<String>,
}

/// Pauses a source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PauseSource {
    /// Why (free text, shown in the status).
    #[serde(default)]
    pub reason: Option<String>,
}

/// Re-runs the backfill of a source: every object kind, or one.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BackfillSource {
    /// One Stripe object kind (`customer`, `product`, `price`, `subscription`, `invoice`,
    /// `charge`, `refund`, `credit_note`, `balance_transaction`, `checkout.session`); every kind
    /// when absent.
    #[serde(default)]
    pub object_kind: Option<String>,
}

/// Rebuilds `revenue_raw` from the archive for a time window (ADR-0074 section 7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReplaySource {
    /// Replay objects fetched at or after this time.
    pub from: Timestamp,
    /// Replay objects fetched before this time.
    pub to: Timestamp,
}

/// What starts a build.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum BuildKind {
    /// The capped incremental build.
    Incremental,
    /// The nightly full build with every test.
    Nightly,
    /// An admin asked for it.
    Manual,
}

impl BuildKind {
    /// The kind of a stored value.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "incremental" => Some(Self::Incremental),
            "nightly" => Some(Self::Nightly),
            "manual" => Some(Self::Manual),
            _ => None,
        }
    }

    /// The stored value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Incremental => "incremental",
            Self::Nightly => "nightly",
            Self::Manual => "manual",
        }
    }
}

/// Queues a build (`POST /revenue/builds`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct QueueBuild {
    /// Defaults to `manual`.
    #[serde(default)]
    pub kind: Option<BuildKind>,
}
