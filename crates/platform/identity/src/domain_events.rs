//! Identity's domain events (plan D15): the `identity.*` types and their content-free payloads.
//!
//! The composition root's identity sink emits them inside identity's transactions (one per
//! [`IdentityEvent`](crate::IdentityEvent) that changes what someone may do), so an event commits
//! or rolls back with the change and its audit row. Payloads hold ids, roles, statuses, data-class
//! names and reason codes, never an email, a name, a token or free text. No type is `activity` or
//! `webhook_public`: KR8's feed tailer turns each `identity.*` item into a re-authentication of the
//! connected sockets and never fans it out.
//!
//! Subjects are external references: `user:<user id>`, `group:<group id>` and `identity:agents`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_events::{Emitter, EventSpec, ModuleEvents};

/// `identity.user.provisioned`.
pub const USER_PROVISIONED: &str = "identity.user.provisioned";
/// `identity.user.role_changed`.
pub const USER_ROLE_CHANGED: &str = "identity.user.role_changed";
/// `identity.user.deactivated`: the user's status became `suspended` or `deactivated`.
pub const USER_DEACTIVATED: &str = "identity.user.deactivated";
/// `identity.user.reactivated`: the user's status is `active` again.
pub const USER_REACTIVATED: &str = "identity.user.reactivated";
/// `identity.session.revoked`.
pub const SESSION_REVOKED: &str = "identity.session.revoked";
/// `identity.token.created`.
pub const TOKEN_CREATED: &str = "identity.token.created";
/// `identity.token.revoked`.
pub const TOKEN_REVOKED: &str = "identity.token.revoked";
/// `identity.grant.changed`: a data-class grant or an agent grant was issued, revoked or (an agent
/// grant) amended.
pub const GRANT_CHANGED: &str = "identity.grant.changed";
/// `identity.agents.frozen`.
pub const AGENTS_FROZEN: &str = "identity.agents.frozen";
/// `identity.agents.unfrozen`.
pub const AGENTS_UNFROZEN: &str = "identity.agents.unfrozen";

/// `identity.invite.created`.
pub const INVITE_CREATED: &str = "identity.invite.created";
/// `identity.invite.resent`.
pub const INVITE_RESENT: &str = "identity.invite.resent";
/// `identity.invite.revoked`.
pub const INVITE_REVOKED: &str = "identity.invite.revoked";
/// `identity.invite.redeemed`.
pub const INVITE_REDEEMED: &str = "identity.invite.redeemed";
/// `identity.user.onboarded`: the person finished the first-run checklist.
pub const USER_ONBOARDED: &str = "identity.user.onboarded";

/// Payload of `identity.user.provisioned` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UserProvisionedV1 {
    /// The new user.
    #[schemars(with = "String")]
    pub user_id: Uuid,
    /// The role the user was created with.
    pub role: String,
}

/// Payload of `identity.user.role_changed` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UserRoleChangedV1 {
    /// The user.
    #[schemars(with = "String")]
    pub user_id: Uuid,
    /// The previous role.
    pub from: String,
    /// The new role.
    pub to: String,
    /// Who changed it (the system user for a bootstrap promotion).
    #[schemars(with = "String")]
    pub by: Uuid,
}

/// Payload of `identity.user.deactivated` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UserDeactivatedV1 {
    /// The user.
    #[schemars(with = "String")]
    pub user_id: Uuid,
    /// The previous status.
    pub from: String,
    /// The new status (`suspended` or `deactivated`).
    pub status: String,
    /// Who changed it.
    #[schemars(with = "String")]
    pub by: Uuid,
}

/// Payload of `identity.user.reactivated` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UserReactivatedV1 {
    /// The user.
    #[schemars(with = "String")]
    pub user_id: Uuid,
    /// The previous status.
    pub from: String,
    /// Who changed it.
    #[schemars(with = "String")]
    pub by: Uuid,
}

/// Payload of `identity.session.revoked` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionRevokedV1 {
    /// The session's user.
    #[schemars(with = "String")]
    pub user_id: Uuid,
    /// The session.
    #[schemars(with = "String")]
    pub session_id: Uuid,
    /// Why: `signed_out`, or the revocation's reason code.
    pub reason: String,
}

/// Payload of `identity.token.created` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TokenCreatedV1 {
    /// The token's user.
    #[schemars(with = "String")]
    pub user_id: Uuid,
    /// The token (its id, never the secret).
    #[schemars(with = "String")]
    pub token_id: Uuid,
}

/// Payload of `identity.token.revoked` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TokenRevokedV1 {
    /// The token's user.
    #[schemars(with = "String")]
    pub user_id: Uuid,
    /// The token.
    #[schemars(with = "String")]
    pub token_id: Uuid,
    /// Why (`revoked`, `self_revoked`, `user_deactivated`, `user_suspended`).
    pub reason: String,
}

/// Payload of `identity.grant.changed` (version 1): a data-class grant (`kind: data_class`) or an
/// agent grant (`kind: agent`) was granted, revoked or amended. The fields that do not apply to the kind
/// are absent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GrantChangedV1 {
    /// `data_class` or `agent`.
    pub kind: String,
    /// `granted`, `revoked` or `amended` (an agent grant's access changed; same grant id).
    pub change: String,
    /// The grant.
    #[schemars(with = "String")]
    pub grant_id: Uuid,
    /// `user` or `group` (data-class grants).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal_kind: Option<String>,
    /// The grantee (data-class grants).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub principal_id: Option<Uuid>,
    /// The class's name (data-class grants).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_class: Option<String>,
    /// The user the agent acts for (agent grants).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub user_id: Option<Uuid>,
}

/// Payload of `identity.agents.frozen` and `identity.agents.unfrozen` (version 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentsEpochV1 {
    /// The agent epoch.
    pub epoch: u32,
}

/// Payload of `identity.invite.created` (version 1). The token and the address are never in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InviteCreatedV1 {
    /// The invite.
    #[schemars(with = "String")]
    pub invite_id: Uuid,
    /// The role the invite grants.
    pub role: String,
    /// SHA-256 of the lowercased invited address, hex.
    pub email_sha256: String,
    /// The admin who invited.
    #[schemars(with = "String")]
    pub by: Uuid,
}

/// Payload of `identity.invite.resent` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InviteResentV1 {
    /// The new invite.
    #[schemars(with = "String")]
    pub invite_id: Uuid,
    /// The invite it replaced.
    #[schemars(with = "String")]
    pub resent_from: Uuid,
    /// The role.
    pub role: String,
    /// SHA-256 of the lowercased invited address, hex.
    pub email_sha256: String,
    /// The admin.
    #[schemars(with = "String")]
    pub by: Uuid,
}

/// Payload of `identity.invite.revoked` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InviteRevokedV1 {
    /// The invite.
    #[schemars(with = "String")]
    pub invite_id: Uuid,
    /// The role.
    pub role: String,
    /// SHA-256 of the lowercased invited address, hex.
    pub email_sha256: String,
    /// `revoked` or `expired`.
    pub reason: String,
    /// The admin.
    #[schemars(with = "String")]
    pub by: Uuid,
}

/// Payload of `identity.invite.redeemed` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InviteRedeemedV1 {
    /// The invite.
    #[schemars(with = "String")]
    pub invite_id: Uuid,
    /// The user the redemption created.
    #[schemars(with = "String")]
    pub user_id: Uuid,
    /// The role the user got.
    pub role: String,
    /// SHA-256 of the lowercased invited address, hex.
    pub email_sha256: String,
    /// The admin who invited.
    #[schemars(with = "String")]
    pub invited_by: Uuid,
}

/// Payload of `identity.user.onboarded` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UserOnboardedV1 {
    /// The user.
    #[schemars(with = "String")]
    pub user_id: Uuid,
    /// How: `completed`.
    pub method: String,
}

/// The `identity.*` event types for `Events::builder().module(..)`: platform-emitted, schema
/// `identity`, no activity and no describer.
#[must_use]
pub fn module_events() -> ModuleEvents {
    ModuleEvents {
        schema: crate::SCHEMA,
        module: "identity",
        emitter: Emitter::Platform,
        events: vec![
            EventSpec::new(USER_PROVISIONED).version::<UserProvisionedV1>(1),
            EventSpec::new(USER_ROLE_CHANGED).version::<UserRoleChangedV1>(1),
            EventSpec::new(USER_DEACTIVATED).version::<UserDeactivatedV1>(1),
            EventSpec::new(USER_REACTIVATED).version::<UserReactivatedV1>(1),
            EventSpec::new(SESSION_REVOKED).version::<SessionRevokedV1>(1),
            EventSpec::new(TOKEN_CREATED).version::<TokenCreatedV1>(1),
            EventSpec::new(TOKEN_REVOKED).version::<TokenRevokedV1>(1),
            EventSpec::new(GRANT_CHANGED).version::<GrantChangedV1>(1),
            EventSpec::new(AGENTS_FROZEN).version::<AgentsEpochV1>(1),
            EventSpec::new(AGENTS_UNFROZEN).version::<AgentsEpochV1>(1),
            EventSpec::new(INVITE_CREATED).version::<InviteCreatedV1>(1),
            EventSpec::new(INVITE_RESENT).version::<InviteResentV1>(1),
            EventSpec::new(INVITE_REVOKED).version::<InviteRevokedV1>(1),
            EventSpec::new(INVITE_REDEEMED).version::<InviteRedeemedV1>(1),
            EventSpec::new(USER_ONBOARDED).version::<UserOnboardedV1>(1),
        ],
        describer: None,
    }
}
