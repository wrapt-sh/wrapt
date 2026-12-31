//! The address of a server Wrapt dials (OV4d2): a server created from a
//! Wrapt without a stable address waits for Wrapt on the pairing port, and an administrator
//! pastes its address when Wrapt cannot read it itself (AWS, Kubernetes). Administrators only,
//! never an agent; setting an address also needs a sign-in from the last 15 minutes.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};

use crate::ThreadsError;

/// Where Wrapt's attempt to reach a waiting server stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunnerJoinState {
    /// Waiting for an address, or for the server to answer.
    Waiting,
    /// Nothing answered at the address; Wrapt keeps trying until the token expires.
    Unreachable,
    /// The server answered and refused: another token or another machine is there.
    Refused,
    /// The server joined: its pairing is recorded.
    Joined,
    /// The one-time token expired before the server joined.
    Expired,
}

impl RunnerJoinState {
    /// The stored string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Unreachable => "unreachable",
            Self::Refused => "refused",
            Self::Joined => "joined",
            Self::Expired => "expired",
        }
    }

    /// Parses the stored string.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "waiting" => Some(Self::Waiting),
            "unreachable" => Some(Self::Unreachable),
            "refused" => Some(Self::Refused),
            "joined" => Some(Self::Joined),
            "expired" => Some(Self::Expired),
            _ => None,
        }
    }
}

/// The join of one server: the address Wrapt dials and how it is going. Never holds the token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RunnerJoin {
    /// The one-time token's id (not the token).
    pub token_id: Uuid,
    /// `host:port` Wrapt dials, once it is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    /// Where it stands.
    pub state: RunnerJoinState,
    /// When the state last changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_at: Option<Timestamp>,
    /// When the token stops working.
    pub expires_at: Timestamp,
}

/// `POST /admin/runner-pairing-tokens/{id}:address`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetJoinAddress {
    /// The server's host name or IP address, with a port when it is not the pairing port (8097).
    pub address: String,
}

/// The address routes of a join (OV4d2).
#[wrapt_core::contract]
#[async_trait]
pub trait ThreadsRunnerJoins: Send + Sync {
    /// Sets or replaces the address Wrapt dials for a join token that is unused and unexpired
    /// (administrators, with a recent sign-in). The state goes back to `waiting`.
    async fn set_join_address(
        &self,
        cx: &Ctx,
        token: Uuid,
        input: SetJoinAddress,
    ) -> Result<RunnerJoin, ThreadsError>;
    /// The join of a token (administrators).
    async fn get_join(&self, cx: &Ctx, token: Uuid) -> Result<RunnerJoin, ThreadsError>;
}
