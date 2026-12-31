//! The seat pool contract (plan AG6a D6, D7; ADR-0054 as decided 2026-10-25: subscription seats,
//! no budgets, no costs, no metering). Buckets, credentials, the summary and the recorded
//! acceptance of pooled seats. A seat secret is accepted by [`SetCredential`] and never appears in
//! any other type of this module, in a log line or in an event payload.

use std::fmt;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::{Ctx, Timestamp, Version};

use crate::{
    BucketAction, BucketId, BucketProvider, BucketSharing, BucketStatus, CredentialType,
    PlanSource, PoolUnit, ThreadsError,
};

/// What the stored credential of a bucket looks like. The secret itself is never returned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CredentialView {
    /// The kind of secret.
    pub credential_type: CredentialType,
    /// The last four characters, to tell two tokens apart.
    pub fingerprint: String,
    /// When the credential was added.
    pub created_at: Timestamp,
    /// When it was last rotated or refreshed.
    pub rotated_at: Option<Timestamp>,
}

/// A supplied nullable member becomes `Some(None)` for null; serde's default handles absence.
fn nullable<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

fn default_plan_source() -> PlanSource {
    PlanSource::Manual
}

/// A seat bucket as the pool screens show it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct PoolBucket {
    /// The bucket id.
    #[schema(value_type = String, format = Uuid)]
    pub id: BucketId,
    /// The label, such as `claude-pool-02`.
    pub label: String,
    /// The provider.
    pub provider: BucketProvider,
    /// The plan, such as `Claude Max`.
    pub plan: String,
    /// Where the plan came from: a pasted credential or an administrator.
    #[serde(default = "default_plan_source")]
    pub plan_source: PlanSource,
    /// The account's email, learned from the credential or typed by an administrator. Pool
    /// responses are administrators' only, so it is shown there and nowhere else.
    #[serde(default)]
    pub account_email: Option<String>,
    /// Set only in the response to a credential rotation whose account differs from the one on
    /// record. The rotation is kept.
    #[serde(default)]
    pub account_warning: Option<String>,
    /// Who may use it.
    pub sharing: BucketSharing,
    /// The holder of a personal or organisation seat.
    #[schema(value_type = Option<String>, format = Uuid)]
    pub holder_id: Option<UserId>,
    /// Concurrent sessions the bucket serves.
    pub slots: i64,
    /// Slots held by active or releasing leases.
    pub in_use: i64,
    /// The sessions holding an active or releasing lease of the bucket (THR-FR-120), oldest
    /// first, as chips the viewer may see: a thread the viewer cannot read has no title.
    #[serde(default)]
    pub holders: Vec<crate::EntityChip>,
    /// Health.
    pub status: BucketStatus,
    /// When a cooling bucket may be used again.
    pub cooling_until: Option<Timestamp>,
    /// The last probe failure; administrators only.
    pub last_error: Option<String>,
    /// When the probe last ran.
    pub last_checked_at: Option<Timestamp>,
    /// Five-hour window use in percent, where reported.
    pub five_hour_pct: Option<f64>,
    /// Weekly window use in percent, where reported.
    pub weekly_pct: Option<f64>,
    /// The credential, without its secret; administrators only.
    pub credential: Option<CredentialView>,
    /// The version for `If-Match`.
    #[schema(value_type = i64)]
    pub version: Version,
}

/// `GET /threads/pool/summary`: "4 of 6 accounts busy" (THR-FR-121).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PoolSummary {
    /// Units in use (leases holding a slot).
    pub busy: i64,
    /// Units the usable buckets offer.
    pub total: i64,
    /// What `busy` and `total` count.
    pub unit: PoolUnit,
    /// Units free right now (healthy buckets only).
    pub free: i64,
    /// Buckets cooling after a rate limit.
    pub cooling: i64,
}

/// The capacity line of the start dialog (THR-FR-124).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CapacityPreview {
    /// Whether the thread would queue now.
    pub would_queue: bool,
    /// Why the thread would queue, from the same function as `Thread.queue_reason`; `None` when
    /// it would not queue (and for an agent that is not enabled).
    #[serde(default)]
    pub reason: Option<crate::QueueReason>,
    /// The sentence the dialog shows. When this agent would queue and the other one would not,
    /// it names both: "Codex capacity is busy (Claude is free)".
    pub message: String,
}

/// Creates a bucket.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateBucket {
    /// A unique label, 1 to 100 characters. Blank or absent: a default from the plan and the
    /// account email (`Claude Max · alice@acme.example`), or `Claude seat N`.
    #[serde(default)]
    pub label: Option<String>,
    /// The provider.
    pub provider: BucketProvider,
    /// The plan, such as `Claude Max`. Blank or absent: learned from the credential.
    #[serde(default)]
    pub plan: Option<String>,
    /// The account email. Blank or absent: learned from the credential.
    #[serde(default)]
    pub account_email: Option<String>,
    /// Who may use it. `personal` and `org_seat` need a holder; `pooled` needs none.
    pub sharing: BucketSharing,
    /// The holder, for `personal` and `org_seat`.
    #[serde(default)]
    #[schema(value_type = Option<String>, format = Uuid)]
    pub holder_id: Option<UserId>,
    /// Concurrent sessions, 1 to 20 (default: 2 for Claude, 1 for Codex).
    #[serde(default)]
    pub slots: Option<i64>,
    /// The credential, added in the same call (`503 seat_store_unconfigured` without a seat key).
    #[serde(default)]
    pub credential: Option<SetCredential>,
}

/// Changes a bucket's label, plan or slots.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateBucket {
    /// A new label.
    #[serde(default)]
    pub label: Option<String>,
    /// A new plan.
    #[serde(default)]
    pub plan: Option<String>,
    /// A new slot count, 1 to 20.
    #[serde(default)]
    pub slots: Option<i64>,
    /// A new account email; omitted keeps it, `null` or a blank string clears it.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    pub account_email: Option<Option<String>>,
}

/// Adds or rotates the credential of a bucket. Write-only: the secret is never returned,
/// logged or stored in the clear.
#[derive(Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetCredential {
    /// The kind of secret; it must fit the bucket's provider.
    pub credential_type: CredentialType,
    /// A Claude OAuth token, or the text of a Codex `auth.json`.
    #[schema(format = Password, write_only, min_length = 1, max_length = 20000)]
    pub secret: String,
}

impl fmt::Debug for SetCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SetCredential")
            .field("credential_type", &self.credential_type)
            .field("secret", &"<redacted>")
            .finish()
    }
}

/// Records the owner's acceptance of pooled seats (ADR-0054 option d).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AcceptPooled {
    /// Why and under which terms the pool is acceptable.
    #[serde(default)]
    pub note: Option<String>,
    /// A reference to the decision (a note key or a link).
    #[serde(default)]
    pub reference: Option<String>,
}

/// A recorded acceptance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PooledAcceptance {
    /// The acceptance id.
    #[schema(value_type = String, format = Uuid)]
    pub id: Uuid,
    /// Who recorded it.
    #[schema(value_type = String, format = Uuid)]
    pub accepted_by: UserId,
    /// When.
    pub accepted_at: Timestamp,
    /// The note.
    pub note: String,
    /// The reference.
    pub reference: String,
}

/// Who pays for the agents' AI use on this instance (OV5d, ADR-0125 section 7). A recorded policy:
/// it does not decide which bucket a thread uses, and it never pools a personal seat.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AiPayerChoice {
    /// The company pays with its own account: an organization seat.
    CompanyAccount,
    /// The pooled seats the administrators added, after the recorded acceptance (ADR-0054).
    PooledSeats,
    /// Everyone brings their own AI account. Not selectable until OV5e.
    BringYourOwn,
}

impl AiPayerChoice {
    /// Every choice, in the order the screen lists them.
    pub const ALL: [Self; 3] = [Self::CompanyAccount, Self::PooledSeats, Self::BringYourOwn];

    /// The stored and wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CompanyAccount => "company_account",
            Self::PooledSeats => "pooled_seats",
            Self::BringYourOwn => "bring_your_own",
        }
    }
}

impl std::str::FromStr for AiPayerChoice {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, ()> {
        Self::ALL.into_iter().find(|c| c.as_str() == s).ok_or(())
    }
}

/// One choice with whether it can be picked now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AiPayerOption {
    /// The choice.
    pub choice: AiPayerChoice,
    /// Whether it can be selected now.
    pub selectable: bool,
    /// Why not, when it cannot be selected; absent otherwise.
    pub reason: Option<String>,
}

/// The stored choice of who pays, and what can be chosen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AiPayerView {
    /// The stored choice; absent until an administrator chooses.
    pub choice: Option<AiPayerChoice>,
    /// The display name of who chose; absent when nobody chose yet or the person was erased.
    pub chosen_by: Option<String>,
    /// When it was chosen.
    pub chosen_at: Option<Timestamp>,
    /// The recorded acceptance of pooled seats this choice rests on, when it is `pooled_seats`.
    pub acceptance: Option<PooledAcceptance>,
    /// Every choice with whether it can be picked now.
    pub options: Vec<AiPayerOption>,
}

/// Changes who pays (a merge patch). Administrators; the first `pooled_seats` choice carries the
/// acceptance of pooled seats and needs a sign-in from the last 15 minutes.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetAiPayer {
    /// The choice.
    pub choice: AiPayerChoice,
    /// The acceptance of pooled seats; required for `pooled_seats` while none is recorded and
    /// ignored for the other choices.
    #[serde(default)]
    pub acceptance: Option<AcceptPooled>,
}

/// The seat pool service (plan D6, D20). The whole pool is administrators' work (ADR-0054,
/// 2026-10-26: members and guests get `403`), and removing a bucket or recording the acceptance of pooled seats also needs a recent
/// sign-in (step-up).
#[wrapt_core::contract]
#[async_trait]
pub trait SeatPoolService: Send + Sync {
    /// The buckets, with their credentials' look (administrators).
    async fn buckets(&self, cx: &Ctx) -> Result<Vec<PoolBucket>, ThreadsError>;
    /// The pool summary (administrators).
    async fn summary(&self, cx: &Ctx) -> Result<PoolSummary, ThreadsError>;
    /// Creates a bucket (administrators).
    async fn create_bucket(
        &self,
        cx: &Ctx,
        input: CreateBucket,
    ) -> Result<PoolBucket, ThreadsError>;
    /// Changes a bucket (administrators).
    async fn update_bucket(
        &self,
        cx: &Ctx,
        id: BucketId,
        input: UpdateBucket,
        expected: Option<Version>,
    ) -> Result<PoolBucket, ThreadsError>;
    /// Adds or rotates a credential (administrators); `503 seat_store_unconfigured` without a key.
    async fn set_credential(
        &self,
        cx: &Ctx,
        id: BucketId,
        input: SetCredential,
    ) -> Result<PoolBucket, ThreadsError>;
    /// Disables, enables or drains a bucket (administrators).
    async fn bucket_action(
        &self,
        cx: &Ctx,
        id: BucketId,
        action: BucketAction,
    ) -> Result<PoolBucket, ThreadsError>;
    /// Removes a bucket (administrators, step-up): it leaves every list and lease choice, its
    /// leases and usage keep their rows. `409 bucket_in_use` while a lease is live, `404` for an
    /// unknown or removed bucket.
    async fn remove_bucket(
        &self,
        cx: &Ctx,
        id: BucketId,
        expected: Option<Version>,
    ) -> Result<(), ThreadsError>;
    /// Runs the health probe on one bucket now (administrators).
    async fn check_bucket(&self, cx: &Ctx, id: BucketId) -> Result<PoolBucket, ThreadsError>;
    /// Records the acceptance of pooled seats (administrators, step-up).
    async fn accept_pooled(
        &self,
        cx: &Ctx,
        input: AcceptPooled,
    ) -> Result<PooledAcceptance, ThreadsError>;
    /// The recorded acceptances, newest first (administrators).
    async fn pooled_acceptances(&self, cx: &Ctx) -> Result<Vec<PooledAcceptance>, ThreadsError>;
    /// Who pays for AI: the stored choice and the options (administrators).
    async fn ai_payer(&self, cx: &Ctx) -> Result<AiPayerView, ThreadsError>;
    /// Records who pays (administrators). `409 no_organization_seat` for `company_account`
    /// without an active organization seat, `409 not_available_yet` for `bring_your_own`; the
    /// first `pooled_seats` choice records the acceptance (step-up) in the same transaction.
    /// Never changes a bucket.
    async fn set_ai_payer(&self, cx: &Ctx, input: SetAiPayer) -> Result<AiPayerView, ThreadsError>;
}
