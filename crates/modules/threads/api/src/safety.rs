//! The per-person kill switch (plan AG6a D13; THR-FR-63, THR-FR-143). The egress views and
//! exceptions of THR-FR-30..32 were dropped (VMs are regular
//! dev machines with internet access).

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;

use crate::ThreadsError;

/// `POST /admin/threads:freezeUser`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FreezeUser {
    /// The person whose threads stop and who cannot start new ones.
    #[schema(value_type = String, format = Uuid)]
    pub user_id: UserId,
    /// Why, up to 1,000 characters. Logged.
    #[serde(default)]
    pub reason: Option<String>,
}

/// `POST /admin/threads:unfreezeUser`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UnfreezeUser {
    /// The person.
    #[schema(value_type = String, format = Uuid)]
    pub user_id: UserId,
}

/// The state of a person's freeze after a call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct UserFreezeView {
    /// The person.
    #[schema(value_type = String, format = Uuid)]
    pub user_id: UserId,
    /// Whether their threads are frozen now.
    pub frozen: bool,
    /// How many of their threads were stopped by this call (0 for an unfreeze or a repeat).
    pub stopped: u32,
}

/// The administrators' per-person kill switch (THR-FR-63, THR-FR-143, ADR-0057 control 13).
#[wrapt_core::contract]
#[async_trait]
pub trait ThreadsAdminService: Send + Sync {
    /// Stops the person's live threads (grants revoked, sandboxes suspended) and refuses their
    /// new starts with `403 agents_frozen` (administrator with a recent sign-in).
    async fn freeze_user(
        &self,
        cx: &Ctx,
        input: FreezeUser,
    ) -> Result<UserFreezeView, ThreadsError>;
    /// Lifts the freeze. Stopped threads stay suspended; the owner resumes them.
    async fn unfreeze_user(
        &self,
        cx: &Ctx,
        input: UnfreezeUser,
    ) -> Result<UserFreezeView, ThreadsError>;
}
