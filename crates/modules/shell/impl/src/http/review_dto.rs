//! Review HTTP bodies and the public, projected proposal schema.
use garde::Validate;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::actor::Actor;
use wrapt_core::id::UserId;
use wrapt_core::principal::DataClass;
use wrapt_core::time::Timestamp;
use wrapt_shell_api::{
    DiffDoc, ProposalAcl, ProposalClass, ProposalDraft, ProposalSource, ProposalState, RejectReason,
};

#[derive(Debug, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct CreateProposalBody {
    #[garde(skip)]
    pub kind: String,
    #[garde(skip)]
    pub target_ref: Option<String>,
    #[garde(skip)]
    pub payload: Value,
    #[garde(skip)]
    pub rationale_md: Option<String>,
    #[serde(default)]
    #[garde(skip)]
    pub sources: Vec<ProposalSource>,
    #[garde(skip)]
    pub confidence: Option<f64>,
    #[garde(skip)]
    pub source_ref: Option<String>,
    #[serde(default)]
    #[garde(skip)]
    pub reviewers: Vec<Uuid>,
    #[garde(skip)]
    pub idempotency_key: String,
    #[serde(default)]
    #[garde(skip)]
    pub test: bool,
    #[garde(skip)]
    pub acl: Option<ProposalAclBody>,
    /// The project a creation lands in, a slug or id; the `project` query parameter wins.
    #[serde(default)]
    #[garde(skip)]
    pub project: Option<String>,
}
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ProposalAclBody {
    pub visibility: String,
    #[serde(default)]
    pub acl_principals: Vec<Uuid>,
    #[schema(value_type=Option<String>)]
    pub data_class: Option<DataClass>,
}
impl TryFrom<CreateProposalBody> for ProposalDraft {
    type Error = wrapt_shell_api::ShellError;
    fn try_from(b: CreateProposalBody) -> Result<Self, Self::Error> {
        let bad = || Self::Error::Invalid("invalid reference or creation ACL".into());
        Ok(Self {
            kind: b.kind,
            target_ref: b
                .target_ref
                .map(|s| s.parse().map_err(|_| bad()))
                .transpose()?,
            payload: b.payload,
            rationale_md: b.rationale_md,
            sources: b.sources,
            confidence: b.confidence,
            source_ref: b.source_ref,
            reviewers: b.reviewers.into_iter().map(UserId::from_uuid).collect(),
            idempotency_key: b.idempotency_key,
            test: b.test,
            review_required: false,
            project: b.project,
            acl: b
                .acl
                .map(|a| {
                    Ok::<_, wrapt_shell_api::ShellError>(ProposalAcl {
                        visibility: wrapt_authz::Visibility::parse(&a.visibility)
                            .ok_or_else(bad)?,
                        acl_principals: a.acl_principals,
                        data_class: a.data_class,
                    })
                })
                .transpose()?,
        })
    }
}
#[derive(Debug, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct RejectBody {
    #[garde(skip)]
    pub reason_code: String,
    #[garde(skip)]
    pub detail_code: Option<String>,
    #[garde(skip)]
    pub note: Option<String>,
}
#[derive(Debug, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct WithdrawBody {
    #[garde(skip)]
    pub note: Option<String>,
}

#[derive(Debug, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ApproveBody {
    #[garde(skip)]
    pub edits: Option<Value>,
    #[garde(skip)]
    pub note: Option<String>,
    #[garde(skip)]
    pub target_version: Option<i64>,
}
#[derive(Debug, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct RetryBody {
    #[garde(skip)]
    pub target_version: Option<i64>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub(super) struct ProposalDto {
    pub id: Uuid,
    pub key: String,
    #[serde(rename = "ref")]
    pub reference: String,
    pub kind: String,
    pub class: ProposalClass,
    pub state: ProposalState,
    pub target_ref: Option<String>,
    pub base_version: Option<i64>,
    pub stale_at: Option<Timestamp>,
    pub rationale_md: Option<String>,
    pub sources: Option<Vec<ProposalSource>>,
    pub confidence: Option<f64>,
    pub redacted: bool,
    pub source_ref: String,
    pub proposer: Actor,
    pub created_by: Uuid,
    pub reviewers: Vec<Uuid>,
    pub decided_by: Option<String>,
    pub decision: Option<DecisionDto>,
    pub policy_outcome: Option<Value>,
    pub applied: Option<AppliedDto>,
    pub error: Option<ErrorDto>,
    pub op: Option<String>,
    pub test: bool,
    pub expires_at: Timestamp,
    pub version: i64,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    #[serde(default)]
    pub diff: Option<DiffDoc>,
    #[serde(default)]
    pub transitions: Option<Vec<TransitionDto>>,
    /// The project the proposal was made in (ADR-0112); null before the backfill reaches it.
    #[serde(default)]
    pub project_id: Option<Uuid>,
}
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub(super) struct DecisionDto {
    pub by: Actor,
    pub at: Timestamp,
    pub reason_code: Option<RejectReason>,
    pub detail_code: Option<String>,
    pub note: Option<String>,
    pub edited: bool,
    pub rebased_from: Option<i64>,
}
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub(super) struct AppliedDto {
    pub version: Option<i64>,
    pub created_ref: Option<String>,
    pub at: Timestamp,
}
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub(super) struct ErrorDto {
    pub code: String,
    pub message: Option<String>,
}
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub(super) struct TransitionDto {
    pub seq: u64,
    pub from: ProposalState,
    pub to: ProposalState,
    pub actor: Actor,
    pub at: Timestamp,
    pub note: Option<String>,
}
impl TryFrom<wrapt_shell_api::Proposal> for ProposalDto {
    type Error = wrapt_shell_api::ShellError;
    fn try_from(p: wrapt_shell_api::Proposal) -> Result<Self, Self::Error> {
        serde_json::from_value(serde_json::to_value(p).map_err(crate::inbox::internal)?)
            .map_err(crate::inbox::internal)
    }
}
