//! Proposals (C8): module handlers, their commit fence, drafts and projected reads.

use std::time::Duration;

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;
use wrapt_authz::Visibility;
use wrapt_core::actor::Actor;
use wrapt_core::id::UserId;
use wrapt_core::principal::DataClass;
use wrapt_core::refs::{HumanKey, Ref};
use wrapt_core::time::Timestamp;
use wrapt_core::{Ctx, ErrorCode, Version, id};

use crate::{DiffValueType, Operation, ProposalClass, ProposalState, RejectReason, ShellError};

id!(
    /// Id of a proposal (`shell.proposal`).
    pub ProposalId
);

/// A monotonically increasing attempt generation, never reset over a proposal's lifetime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Attempt(pub u64);

/// A resolved target owned by the handler's module.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    /// Its canonical reference.
    pub reference: Ref,
    /// Its graph id.
    pub id: Uuid,
}

/// Internal handler view. It is never serialized as the public read DTO.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProposalView {
    /// Proposal id.
    pub id: ProposalId,
    /// Human key (`PC-n`).
    pub key: HumanKey,
    /// Registered kind.
    pub kind: String,
    /// Rendering and application class.
    pub class: ProposalClass,
    /// Durable state.
    pub state: ProposalState,
    /// Target, absent for an unapplied creation.
    pub target: Option<Target>,
    /// Expected target version.
    pub base_version: Option<Version>,
    /// Module-owned change, with authoritative submit-time `before` values.
    pub payload: Value,
    /// Reviewer edits.
    pub edits: Option<Value>,
    /// Authoritative values at approval, after any rebase.
    pub validated: Option<Value>,
    /// Recorded module result, including its inverse.
    pub applied: Option<Applied>,
    /// Proposer, including an agent's accountable user.
    pub proposer: Actor,
    /// Accountable user.
    pub created_by: UserId,
}

/// One apply attempt; retries carry a larger generation of the same ledger operation.
#[derive(Debug, Serialize)]
pub struct ApplyCall<'a> {
    /// Internal proposal view.
    pub view: &'a ProposalView,
    /// Reviewer edits, if any.
    pub edits: Option<&'a Value>,
    /// Generation to check against the module's fence.
    pub attempt: Attempt,
}

/// An [`ApplyCall`] as a handler in another program gets it.
#[derive(Debug, Serialize, Deserialize)]
pub struct SentApplyCall {
    /// See [`ApplyCall::view`].
    pub view: ProposalView,
    /// See [`ApplyCall::edits`].
    pub edits: Option<Value>,
    /// See [`ApplyCall::attempt`].
    pub attempt: Attempt,
}

impl SentApplyCall {
    /// What to give the handler.
    #[must_use]
    pub const fn call(&self) -> ApplyCall<'_> {
        ApplyCall {
            view: &self.view,
            edits: self.edits.as_ref(),
            attempt: self.attempt,
        }
    }
}

/// One undo attempt.
#[derive(Debug, Serialize)]
pub struct RevertCall<'a> {
    /// Internal proposal view.
    pub view: &'a ProposalView,
    /// Recorded change to undo.
    pub applied: &'a Applied,
    /// Generation to check against the module's fence.
    pub attempt: Attempt,
}

/// A [`RevertCall`] as a handler in another program gets it.
#[derive(Debug, Serialize, Deserialize)]
pub struct SentRevertCall {
    /// See [`RevertCall::view`].
    pub view: ProposalView,
    /// See [`RevertCall::applied`].
    pub applied: Applied,
    /// See [`RevertCall::attempt`].
    pub attempt: Attempt,
}

impl SentRevertCall {
    /// What to give the handler.
    #[must_use]
    pub const fn call(&self) -> RevertCall<'_> {
        RevertCall {
            view: &self.view,
            applied: &self.applied,
            attempt: self.attempt,
        }
    }
}

/// A handler's authoritative lower bound on how a proposal may be applied, whatever the
/// proposer's own policy says (a page's agent policy reaches the gate this way).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyFloor {
    /// Never applied directly: `Direct` and `DirectAbove` become `Review`.
    Review,
    /// Refused outright.
    Deny,
}

/// Authoritative validation result, never the proposer's claimed `before` values.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Validated {
    /// Current target version.
    pub version: Option<Version>,
    /// Changed fields; each must be writable by `cx`.
    pub fields: Vec<String>,
    /// Data classes needed to see all content-bearing proposal metadata.
    pub field_classes: Vec<DataClass>,
    /// Current changed-field values, only those `cx` may read. Missing fields fail empty guards.
    pub current: Map<String, Value>,
    /// The handler's floor on the apply mode; `None` leaves the caller's policy alone.
    #[serde(default)]
    pub policy_floor: Option<PolicyFloor>,
    /// For creation kinds, the authoritative ACL of the destination.
    #[serde(default)]
    pub acl: Option<ProposalAcl>,
}

/// Durable result recorded in the module's transaction with the effect.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Applied {
    /// Target version after the write.
    pub version: Option<Version>,
    /// Newly created entity's reference, for a creation.
    pub created_ref: Option<Ref>,
    /// Newly created entity's graph id, for binding the proposal.
    pub created_id: Option<Uuid>,
    /// Commit's logical time.
    pub at: Timestamp,
    /// Overwritten values read inside the write transaction; never exposed as a read DTO.
    pub inverse: Value,
}

/// Durable result of reversing a change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reverted {
    /// Target version after the reversal.
    pub version: Option<Version>,
    /// Reversal's logical time.
    pub at: Timestamp,
}

/// Definitive settlement after serializing on the module's ledger row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Settled {
    /// The apply committed; return its original result.
    Applied(Applied),
    /// The revert committed; return its original result.
    Reverted(Reverted),
    /// Every attempt through the requested generation is durably fenced without an effect.
    NotApplied,
    /// The effect may or may not have happened and can never be settled (a provider accepted or
    /// lost a request that cannot be looked up). The proposal fails with `outcome_unknown`, `:retry`
    /// is refused for it and the reconciler stops (ADR-0090, 2026-11-03 amendment).
    Uncertain,
}

/// A module handler failure. Certain errors promise the call committed nothing and never will.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApplyError {
    /// Refused before COMMIT (including field authorization or bad edits).
    #[error("{code}: {message}")]
    Refused {
        /// Stable API code.
        code: ErrorCode,
        /// Explanation containing only values `cx` may read.
        message: String,
    },
    /// The target moved beyond the proposal's base version.
    #[error("proposal is stale")]
    Stale {
        /// Current version and values, redacted for `cx`.
        current: Value,
    },
    /// The target moved beyond the version being reverted.
    #[error("revert conflict")]
    Conflict {
        /// Current version and values, redacted for `cx`.
        current: Value,
    },
    /// The handler declines this request in the proposal's current state with a stable `reason`
    /// (`mail_not_enabled`); it answers 409 `conflict` with that `reason`. Certain: nothing was
    /// committed.
    #[error("{reason}: {message}")]
    Declined {
        /// Stable machine-readable reason code.
        reason: String,
        /// Explanation containing only values `cx` may read.
        message: String,
    },
    /// This kind cannot be reverted (for example an outbound action).
    #[error("unsupported operation")]
    Unsupported,
    /// Settlement fenced this attempt before it could have any effect.
    #[error("attempt fenced")]
    Fenced,
    /// The result is uncertain, including any failure of COMMIT or a lost connection.
    #[error("unknown result: {0}")]
    Unknown(String),
}

impl ApplyError {
    /// Whether this error guarantees no effect now or later from the call.
    #[must_use]
    pub const fn is_certain(&self) -> bool {
        match self {
            Self::Refused { .. }
            | Self::Stale { .. }
            | Self::Conflict { .. }
            | Self::Declined { .. }
            | Self::Unsupported
            | Self::Fenced => true,
            Self::Unknown(_) => false,
        }
    }
}

/// Settlement failed; the shell must leave the intent for another reconciliation.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[error("settlement unavailable: {0}")]
pub struct SettleError(pub String);

/// The owning module's application boundary (D3). Implementations must honor all six obligations:
///
/// 1. Keep one ledger row per `(proposal_id, operation)` with `fenced_through` and a recorded
///    result. Apply/revert first insert it if absent, then lock it in the write transaction.
///    Return an existing result unchanged before checking either authorization or the fence;
///    otherwise refuse generations at or below the fence. Record the result with the change.
///    Settle inserts and locks the same row, returning its result or committing a raised fence
///    before returning `NotApplied`. It serializes with even a stalled COMMIT and late BEGIN.
/// 2. Return certain errors only before sending COMMIT. After a successful COMMIT return the
///    recorded result. COMMIT failures and lost acknowledgements are `Unknown`.
/// 3. Authorize every changed field with `cx` in the module service on every fresh call, including
///    reconciliation and every field of `applied.inverse` on revert. Refuse forbidden writes
///    with `Forbidden`. Do not consult agent write policy; the gate already evaluated it.
/// 4. Apply checks `base_version` (`Stale` otherwise). Revert restores the recorded inverse only
///    at `applied.version` (`Conflict` otherwise). Outbound reversals are `Unsupported`.
/// 5. Settle does not authorize: it only reads and fences.
/// 6. Messages, current values and diff rows contain only values `cx` may read.
#[wrapt_core::contract]
#[async_trait]
pub trait ApplyHandler: Send + Sync {
    /// Registered `<module>.<name>` with a known module other than `review`.
    fn kind(&self) -> &'static str;
    /// The class of this kind.
    fn class(&self) -> ProposalClass;
    /// An override of the shell's default 14-day expiry.
    fn expires_after(&self) -> Option<Duration> {
        None
    }
    /// Whether a reviewer may edit an `outbound_action` of this kind on approval (the on-behalf-of
    /// person only). Other classes keep their own edit rules.
    fn editable(&self) -> bool {
        false
    }
    /// Called by `approve` before any state change, with the edits the approver sent already
    /// in `p.edits`. A refusal (usually [`ApplyError::Declined`]) leaves the proposal `pending`
    /// and commits nothing.
    async fn validate_approval(&self, _cx: &Ctx, _p: &ProposalView) -> Result<(), ApplyError> {
        Ok(())
    }
    /// The project a creation of this kind lands in when its payload or parent fixes it (ADR-0112,
    /// Projects FU2), resolved and authorized for `cx`; `None` when the kind leaves the choice to
    /// the shell (the default). The shell refuses a draft naming another project, stores this one
    /// and, on approval, declines when the payload (after edits) now names a different one.
    async fn destination_project(
        &self,
        _cx: &Ctx,
        _p: &ProposalView,
    ) -> Result<Option<uuid::Uuid>, ApplyError> {
        Ok(None)
    }
    /// Validate the effective changes and return authoritative readable current values.
    async fn validate(
        &self,
        cx: &Ctx,
        p: &ProposalView,
        edits: Option<&Value>,
    ) -> Result<Validated, ApplyError>;
    /// Apply once, serializing on the module ledger before changing anything.
    async fn apply(
        &self,
        cx: &Ctx,
        #[sent_as(SentApplyCall)] call: &ApplyCall<'_>,
    ) -> Result<Applied, ApplyError>;
    /// Revert once with field-level authorization and a version check.
    async fn revert(
        &self,
        cx: &Ctx,
        #[sent_as(SentRevertCall)] call: &RevertCall<'_>,
    ) -> Result<Reverted, ApplyError>;
    /// Return the recorded result or durably fence every attempt through `through`.
    async fn settle(
        &self,
        proposal_id: ProposalId,
        op: Operation,
        through: Attempt,
    ) -> Result<Settled, SettleError>;
    /// Render the effective, per-field readable diff. `before` comes from the inverse, approval
    /// values, or submit values in that order; `after` includes edits. Edited rows retain the
    /// original proposal in `proposed` (or `proposed_md`).
    async fn render_diff(&self, cx: &Ctx, p: &ProposalView) -> Result<DiffDoc, ApplyError>;
}

/// A cited source. References are resolved for the proposer before counting independence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, utoipa::ToSchema)]
pub struct ProposalSource {
    /// Display label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Source URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Canonical internal reference.
    #[serde(rename = "ref", default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    #[schema(value_type = Option<String>)]
    pub reference: Option<Ref>,
    /// Source excerpt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote: Option<String>,
}

/// A patch row's source (ADR-0027 requires a label here).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, utoipa::ToSchema)]
pub struct DiffSource {
    /// Display label.
    pub label: String,
    /// Source URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Entity reference.
    #[serde(rename = "ref", default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    /// Excerpt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote: Option<String>,
}

/// One effective field change.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, utoipa::ToSchema)]
pub struct DiffRow {
    /// Module field name.
    pub field: String,
    /// Display label.
    pub label: String,
    /// Typed renderer.
    pub value_type: DiffValueType,
    /// Authoritative overwritten value.
    pub before: Value,
    /// Effective value, including any reviewer edit.
    pub after: Value,
    /// Citation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<DiffSource>,
    /// Proposer confidence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,
    /// Whether a reviewer edited this row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited: Option<bool>,
    /// Original proposed value on an edited row; explicit null is preserved.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present_value"
    )]
    pub proposed: Option<Value>,
}

fn present_value<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(d).map(Some)
}

/// A field of a proposed new entity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, utoipa::ToSchema)]
pub struct DiffField {
    /// Display label.
    pub label: String,
    /// Proposed value.
    pub value: Value,
    /// Module-defined renderer name.
    pub value_type: String,
}

/// Who an outbound action would be sent as.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, utoipa::ToSchema)]
pub struct DiffSender {
    /// Display name.
    pub name: String,
    /// Address the message is sent from.
    pub address: String,
}

/// ADR-0027's proposal diff, with the effective reviewer edits (D3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, utoipa::ToSchema)]
#[serde(tag = "class", rename_all = "snake_case")]
pub enum DiffDoc {
    /// Field changes.
    EntityPatch {
        /// Readable effective rows.
        rows: Vec<DiffRow>,
    },
    /// A new entity.
    EntityCreate {
        /// Module entity kind.
        entity_kind: String,
        /// Readable fields.
        fields: Vec<DiffField>,
    },
    /// A Markdown replacement.
    LongText {
        /// Module field name.
        field: String,
        /// Authoritative overwritten Markdown.
        before_md: String,
        /// Effective replacement Markdown.
        after_md: String,
        /// Original draft when a reviewer edited it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proposed_md: Option<String>,
    },
    /// An outbound draft; it always needs human review.
    OutboundAction {
        /// Delivery channel.
        channel: String,
        /// Draft text.
        text: String,
        /// Channel length limit.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u64>,
        /// Requested delivery time (scheduled sends are a follow-up).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        send_at: Option<String>,
        /// Intended recipients.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        recipients: Option<Vec<String>>,
        /// Copied recipients.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cc: Option<Vec<String>>,
        /// Subject line, for channels that have one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subject: Option<String>,
        /// The would-be sender, from the handler's preview.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sender: Option<DiffSender>,
    },
}

/// ACL of an unapplied creation; authorization uses its creating module's resource.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposalAcl {
    /// Organization or restricted visibility.
    #[serde(with = "visibility")]
    pub visibility: Visibility,
    /// ACL users and groups.
    pub acl_principals: Vec<Uuid>,
    /// Content class, if any.
    pub data_class: Option<DataClass>,
}

mod visibility {
    use super::*;
    pub fn serialize<S: serde::Serializer>(v: &Visibility, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(v.as_str())
    }
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Visibility, D::Error> {
        let s = String::deserialize(d)?;
        Visibility::parse(&s).ok_or_else(|| serde::de::Error::custom("unknown visibility"))
    }
}

/// A proposal as received; the shell derives the accountable user and source from `cx`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProposalDraft {
    /// Registered handler kind.
    pub kind: String,
    /// Target reference, absent for a creation.
    pub target_ref: Option<Ref>,
    /// Module-owned change.
    pub payload: Value,
    /// Explanation in Markdown.
    pub rationale_md: Option<String>,
    /// At most 20 citations.
    #[serde(default)]
    pub sources: Vec<ProposalSource>,
    /// Confidence in [0, 1].
    pub confidence: Option<f64>,
    /// Optional source assertion; agents must match their credential; system may name one.
    pub source_ref: Option<String>,
    /// Reviewers, defaulting to the accountable user when empty.
    #[serde(default)]
    pub reviewers: Vec<UserId>,
    /// Replay identity, scoped to the accountable user and derived source.
    pub idempotency_key: String,
    /// Record only; never decide, expire or notify.
    #[serde(default)]
    pub test: bool,
    /// A creation's proposed ACL, defaulting to organization visibility when absent.
    pub acl: Option<ProposalAcl>,
    /// The caller asks for review itself: never applied directly (same effect as a `Review`
    /// floor). Absent from the stored submission when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub review_required: bool,
    /// The project a creation lands in, a slug or id (the text a `project` parameter carries).
    /// Absent: the caller's bound or only project, the first project while isolation is off. A
    /// kind that fixes its destination (its payload or parent) declares it and wins. Absent from
    /// the stored submission when not given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

/// Result of submitting, including whether an identical request was replayed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Submitted {
    /// Projected proposal visible to the caller.
    pub proposal: Proposal,
    /// True for an idempotent replay (HTTP 200 rather than 201).
    pub replayed: bool,
}

/// The gate's result after storing the intent and, when allowed, attempting it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateOutcome {
    /// Policy application committed.
    Applied {
        /// Proposal key.
        key: HumanKey,
        /// Module's recorded result.
        applied: Applied,
    },
    /// Waiting for human review.
    Proposed(HumanKey),
    /// Test or record-only proposal.
    Recorded(HumanKey),
    /// Policy intent with an uncertain result; reconciliation will settle it.
    Pending(HumanKey),
    /// Policy denied the write.
    Denied,
}

/// A person's recorded decision; free text is projected per reader.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProposalDecision {
    /// Decider.
    pub by: Actor,
    /// Decision time.
    pub at: Timestamp,
    /// Closed rejection reason, always shown.
    pub reason_code: Option<RejectReason>,
    /// Module detail, hidden without every changed field's class.
    pub detail_code: Option<String>,
    /// Reader-projected decision note.
    pub note: Option<String>,
    /// Whether the reviewer edited the change.
    pub edited: bool,
    /// Original base when approval rebased it.
    pub rebased_from: Option<Version>,
}

/// Public application summary; the inverse never leaves through this type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppliedSummary {
    /// Target version after application.
    pub version: Option<Version>,
    /// Newly created entity, if any.
    pub created_ref: Option<Ref>,
    /// Application time.
    pub at: Timestamp,
}

/// Latest certain operation failure, with a projected message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposalError {
    /// Stable code, always shown.
    pub code: String,
    /// Message, hidden without every changed field's class.
    pub message: Option<String>,
}

/// One state change, with a reader-projected note.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProposalTransition {
    /// Gap-free transition sequence.
    pub seq: u64,
    /// Previous state.
    pub from: ProposalState,
    /// Resulting state.
    pub to: ProposalState,
    /// Who caused it.
    pub actor: Actor,
    /// Change time.
    pub at: Timestamp,
    /// Note, hidden without every changed field's class.
    pub note: Option<String>,
}

/// Projected D15 read DTO. It has no payload, submitted draft, edits, validated values, inverse
/// or guard configuration. A handler supplies a separately field-redacted effective diff.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Proposal {
    /// Proposal id.
    pub id: ProposalId,
    /// Human key.
    pub key: HumanKey,
    /// Canonical graph reference.
    #[serde(rename = "ref")]
    pub reference: Ref,
    /// Registered kind.
    pub kind: String,
    /// Rendering class.
    pub class: ProposalClass,
    /// Durable state.
    pub state: ProposalState,
    /// Bound target, absent until a creation applies.
    pub target_ref: Option<Ref>,
    /// Expected target version.
    pub base_version: Option<Version>,
    /// Last stale approval time.
    pub stale_at: Option<Timestamp>,
    /// Reader-projected rationale.
    pub rationale_md: Option<String>,
    /// Reader-projected citations (null when redacted).
    pub sources: Option<Vec<ProposalSource>>,
    /// Reader-projected confidence.
    pub confidence: Option<f64>,
    /// Content-bearing metadata was hidden from this reader.
    pub redacted: bool,
    /// Derived source identity.
    pub source_ref: String,
    /// Proposing actor.
    pub proposer: Actor,
    /// Accountable user.
    pub created_by: UserId,
    /// Reviewers.
    pub reviewers: Vec<UserId>,
    /// `user` or `policy`, when decided.
    pub decided_by: Option<String>,
    /// Reader-projected decision.
    pub decision: Option<ProposalDecision>,
    /// Policy configuration and guard results, with no proposer values.
    pub policy_outcome: Option<Value>,
    /// Public application summary.
    pub applied: Option<AppliedSummary>,
    /// Reader-projected latest error.
    pub error: Option<ProposalError>,
    /// In-flight durable intent: `apply`, `retry` or `revert`.
    pub op: Option<String>,
    /// Recorded test proposal.
    pub test: bool,
    /// Expiry time.
    pub expires_at: Timestamp,
    /// Proposal's optimistic concurrency version.
    pub version: Version,
    /// Creation time.
    pub created_at: Timestamp,
    /// Last update time.
    pub updated_at: Timestamp,
    /// Effective per-field readable diff, included on get.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<DiffDoc>,
    /// Reader-projected history, included on get.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transitions: Option<Vec<ProposalTransition>>,
    /// The destination project at propose time (ADR-0112); null for a proposal the backfill has
    /// not reached, which reads as the first project.
    #[serde(default)]
    pub project_id: Option<uuid::Uuid>,
}

/// The service modules call before opening their own gated write transaction.
#[wrapt_core::contract(remote = "proposals")]
#[async_trait]
pub trait ProposalService: Send + Sync {
    /// Validate, authorize and store an explicit proposal; identical submissions replay.
    async fn submit(&self, cx: &Ctx, draft: ProposalDraft) -> Result<Submitted, ShellError>;
    /// Evaluate the grant's policy and guards and run the durable policy path if allowed.
    async fn gate(&self, cx: &Ctx, draft: ProposalDraft) -> Result<GateOutcome, ShellError>;
    /// Read with the current target ACL and per-reader projection; missing kinds have no diff.
    async fn get(&self, cx: &Ctx, key: &HumanKey) -> Result<Proposal, ShellError>;
}

#[cfg(test)]
mod tests {
    use serde::de::DeserializeOwned;
    use wrapt_core::samples::samples;

    use super::*;

    /// A caller sends the borrowed call, and the other program reads the owned one.
    #[test]
    fn a_call_and_its_sent_form_have_the_same_json() {
        fn same<T: Serialize + DeserializeOwned>(borrowed: impl Fn(&T) -> Value) {
            for sent in samples::<T>().unwrap() {
                assert_eq!(borrowed(&sent), serde_json::to_value(&sent).unwrap());
            }
        }
        same::<SentApplyCall>(|sent| serde_json::to_value(sent.call()).unwrap());
        same::<SentRevertCall>(|sent| serde_json::to_value(sent.call()).unwrap());
    }
}
