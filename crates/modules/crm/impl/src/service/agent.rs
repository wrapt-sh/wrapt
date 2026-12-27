//! Agent writes (CC4 D16, C8): what an agent may do through REST (and later MCP), and how a write
//! that must be reviewed becomes a proposal. Floors go through `ProposalService::gate` with
//! `review_required = true` whatever the grant: every write of a loop run, `crm.propose_field`,
//! and Won and Lost. Otherwise the grant's `crm:write` policy decides inside the gate (`direct`
//! applies through the handler, `review` proposes, `deny` refuses); the handlers add the
//! human-source floor.

use std::sync::Arc;

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_authz::{Action, WriteDecision, agent_write_policy};
use wrapt_core::actor::AgentKind;
use wrapt_core::{Actor, Ctx, Version};
use wrapt_crm_api::{AddContact, CloseDeal, CreateCompany, CrmError, PersonRef};
use wrapt_shell_api::{GateOutcome, ProposalDraft, ProposalService, ShellError};

use super::{Failure, Service, invalid, unavailable};
use crate::apply::{CLOSE_KIND, CREATE_KIND, FIELD_KIND, MERGE_KIND, MergePayload};

/// A batch of agent writes holds at most this many items (the MCP tools batch, group G4).
#[allow(dead_code)]
pub(crate) const MAX_BATCH: usize = 20;

/// What a caller says about an agent write besides the change itself.
#[derive(Debug, Clone, Default)]
pub(crate) struct Meta {
    pub(crate) reason: Option<String>,
    pub(crate) confidence: Option<f64>,
    pub(crate) evidence: Option<Value>,
    pub(crate) idempotency_key: Option<String>,
}

/// What the gate did with a write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Gated {
    /// Applied now, by policy; a creation names what it made.
    Applied { created: Option<String> },
    /// Waiting for a reviewer (`202 proposed`).
    Proposed(String),
    /// Decided by policy; the apply is settling (`202 proposed`).
    Pending(String),
    /// Recorded only (`202`).
    Recorded(String),
}

impl Gated {
    /// The proposal key of a write that did not apply.
    #[allow(dead_code)]
    pub(crate) fn proposal(&self) -> Option<&str> {
        match self {
            Self::Applied { .. } => None,
            Self::Proposed(k) | Self::Pending(k) | Self::Recorded(k) => Some(k),
        }
    }
}

fn loop_run(cx: &Ctx) -> bool {
    matches!(cx.actor(), Actor::Agent { agent, .. } if agent.kind == AgentKind::LoopRun)
}

/// Whether the agent's `crm:write` policy refuses writes.
fn denied(cx: &Ctx) -> Result<bool, CrmError> {
    Ok(
        agent_write_policy(cx.principal(), "crm:write".parse().map_err(unavailable)?)
            == WriteDecision::Deny,
    )
}

/// Refuses a batch over [`MAX_BATCH`].
#[allow(dead_code)]
pub(crate) fn check_batch(len: usize) -> Result<(), CrmError> {
    if len > MAX_BATCH {
        return Err(invalid(
            "/items",
            "At most 20 writes may be sent in one batch.",
        ));
    }
    Ok(())
}

fn shell_failure(error: ShellError, expected: Option<Version>) -> Failure {
    match error {
        ShellError::NotFound => CrmError::NotFound.into(),
        ShellError::Forbidden | ShellError::PolicyRefused(_) => CrmError::Forbidden.into(),
        ShellError::Invalid(message) => invalid("/", &message).into(),
        ShellError::Conflict(_) => CrmError::Conflict { existing: None }.into(),
        ShellError::Stale { current } | ShellError::RevertConflict { current } => {
            let version = current
                .get("version")
                .and_then(Value::as_i64)
                .and_then(|v| Version::try_from(v).ok())
                .or(expected);
            match version {
                Some(current) => CrmError::VersionConflict { current }.into(),
                None => CrmError::Conflict { existing: None }.into(),
            }
        }
        ShellError::VersionConflict => match expected {
            Some(current) => CrmError::VersionConflict { current }.into(),
            None => CrmError::Conflict { existing: None }.into(),
        },
        other => unavailable(other).into(),
    }
}

impl Service {
    fn proposals(&self) -> Result<Arc<dyn ProposalService>, CrmError> {
        self.deps.gate.get().cloned().ok_or(CrmError::Unavailable)
    }

    /// Stores the draft through the gate. `force_review` holds the write for a person whatever
    /// the grant says; a loop run's write is always held.
    #[allow(clippy::too_many_arguments)]
    async fn gate_draft(
        &self,
        cx: &Ctx,
        kind: &str,
        target: Option<&str>,
        mut payload: Value,
        meta: Meta,
        expected: Option<Version>,
        force_review: bool,
    ) -> Result<Gated, Failure> {
        self.module_access(cx, Action::Write)?;
        if denied(cx)? {
            return Err(CrmError::Forbidden.into());
        }
        if let (Some(evidence), Some(object)) = (&meta.evidence, payload.as_object_mut()) {
            object.insert("evidence".into(), evidence.clone());
        }
        let gate = self.proposals()?;
        let draft = ProposalDraft {
            kind: kind.to_owned(),
            target_ref: target
                .map(str::parse)
                .transpose()
                .map_err(|_| CrmError::NotFound)?,
            payload,
            rationale_md: meta.reason,
            sources: Vec::new(),
            confidence: meta.confidence,
            source_ref: None,
            reviewers: Vec::new(),
            idempotency_key: meta
                .idempotency_key
                .unwrap_or_else(|| Uuid::now_v7().to_string()),
            test: false,
            acl: None,
            review_required: force_review || loop_run(cx),
            project: None,
        };
        Ok(
            match gate
                .gate(cx, draft)
                .await
                .map_err(|e| shell_failure(e, expected))?
            {
                GateOutcome::Applied { applied, .. } => Gated::Applied {
                    created: applied.created_ref.map(|r| r.to_string()),
                },
                GateOutcome::Proposed(key) => Gated::Proposed(key.to_string()),
                GateOutcome::Pending(key) => Gated::Pending(key.to_string()),
                GateOutcome::Recorded(key) => Gated::Recorded(key.to_string()),
                GateOutcome::Denied => return Err(CrmError::Forbidden.into()),
            },
        )
    }

    /// An agent's field change to `C-`, `D-` or `P-` `key` (`crm.field`): it needs the version it
    /// overwrites (`428` otherwise).
    pub(crate) async fn propose_field(
        &self,
        cx: &Ctx,
        key: &str,
        changes: Value,
        expected: Option<Version>,
        meta: Meta,
        force_review: bool,
    ) -> Result<Gated, Failure> {
        let base = expected.ok_or(CrmError::PreconditionRequired)?;
        self.gate_draft(
            cx,
            FIELD_KIND,
            Some(key),
            json!({"changes": changes, "base_version": base}),
            meta,
            expected,
            force_review,
        )
        .await
    }

    /// An agent's close of a deal as won or lost (`crm.deal_close`): always reviewed.
    pub(crate) async fn propose_close(
        &self,
        cx: &Ctx,
        key: &str,
        input: &CloseDeal,
        expected: Option<Version>,
        meta: Meta,
    ) -> Result<Gated, Failure> {
        let base = expected.ok_or(CrmError::PreconditionRequired)?;
        let mut payload = serde_json::to_value(input).map_err(unavailable)?;
        payload["base_version"] = json!(base);
        self.gate_draft(cx, CLOSE_KIND, Some(key), payload, meta, expected, true)
            .await
    }

    /// An agent's merge of `key` (the loser) into `payload.into` (`crm.merge`): always reviewed,
    /// whatever the grant says, and applied only by an administrator's approval (D1, D11).
    pub(crate) async fn propose_merge(
        &self,
        cx: &Ctx,
        key: &str,
        payload: &MergePayload,
        meta: Meta,
    ) -> Result<Gated, Failure> {
        let payload = serde_json::to_value(payload).map_err(unavailable)?;
        self.gate_draft(cx, MERGE_KIND, Some(key), payload, meta, None, true)
            .await
    }

    /// An agent's new company, with its deal when asked (`crm.create`).
    pub(crate) async fn propose_company(
        &self,
        cx: &Ctx,
        input: &CreateCompany,
        meta: Meta,
    ) -> Result<Gated, Failure> {
        // The project is resolved now and fixed in the payload, so the review applies there.
        let mut input = input.clone();
        let project = self
            .for_create(input.project.as_deref())
            .project(cx, true)
            .await?;
        input.project = Some(project.to_string());
        let mut company = serde_json::to_value(&input).map_err(unavailable)?;
        let deal = company
            .as_object_mut()
            .and_then(|o| o.remove("deal"))
            .filter(|d| !d.is_null());
        let mut payload = json!({"entity": "company", "company": company});
        if let Some(deal) = deal {
            payload["deal"] = deal;
        }
        self.gate_draft(cx, CREATE_KIND, None, payload, meta, None, false)
            .await
    }

    /// The contact of `company` and `person` as the caller may read it (after a gated add).
    pub(crate) async fn contact_of(
        &self,
        cx: &Ctx,
        company: &str,
        person: &str,
    ) -> Result<wrapt_crm_api::Contact, Failure> {
        let c =
            crate::repo::parse_key(wrapt_crm_api::COMPANY, company).ok_or(CrmError::NotFound)?;
        let p = crate::repo::parse_key(wrapt_crm_api::PERSON, person).ok_or(CrmError::NotFound)?;
        let mut tx = self.begin(cx).await?;
        let company = crate::repo::read_company(&mut tx, cx.principal(), c, false, false).await?;
        let person = crate::repo::read_person(&mut tx, cx.principal(), p, false).await?;
        super::view::contact(&mut tx, cx.principal(), company.id, person.id).await
    }

    /// An agent's new contact of a company (`crm.create`).
    pub(crate) async fn propose_contact(
        &self,
        cx: &Ctx,
        company: &str,
        input: &AddContact,
        meta: Meta,
    ) -> Result<Gated, Failure> {
        let person = match &input.person {
            PersonRef::Existing(key) => json!(key),
            PersonRef::New(new) => serde_json::to_value(new).map_err(unavailable)?,
        };
        let payload = json!({
            "entity": "contact",
            "company": company,
            "person": person,
            "title": input.title,
            "primary": input.is_primary_contact,
        });
        self.gate_draft(cx, CREATE_KIND, None, payload, meta, None, false)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_batch_of_twenty_passes_and_twenty_one_is_refused() {
        assert!(check_batch(MAX_BATCH).is_ok());
        assert!(matches!(
            check_batch(MAX_BATCH + 1),
            Err(CrmError::Invalid(_))
        ));
    }
}
