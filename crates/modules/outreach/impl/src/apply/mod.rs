//! The `outreach.send` proposal handler (ADR-0110 sections 4 and 11, addendum 2.7): class
//! `outbound_action`, always held for a person. The approver's click sends the mail from the
//! approver's own Gmail connection, through the same send service and claim row as a person's
//! Send click (keyed `proposal:<id>`), under the C8 ledger in `outreach.apply_ledger`.
//!
//! The payload carries `to`, `cc`, `subject`, `text`, `source_ref`, `subject_refs` and
//! `on_behalf_of`. A reviewer who is the on-behalf-of person may edit `subject`, `to`, `cc` and
//! `text` on approval (the shell enforces who); the edits are re-validated here. A send is never
//! reverted (`Unsupported`).

pub(crate) mod ledger;

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Map, Value};
use wrapt_core::{Ctx, ErrorCode};
use wrapt_outreach_api::{OutreachError, OutreachSendBody, SEND_KIND, SourceKind};
use wrapt_shell_api::{
    Applied, ApplyCall, ApplyError, ApplyHandler, DiffDoc, DiffSender, Operation, PolicyFloor,
    ProposalClass, ProposalId, ProposalView, RevertCall, Reverted, SettleError, Settled, Validated,
};

use crate::LateOutreach;
use crate::repo;
use crate::service::Service;
use crate::service::proposal::{ProposalMail, apply_error};
use crate::service::validate::check;

/// The fields a reviewer may change on approval.
const EDITABLE: [&str; 4] = ["subject", "to", "cc", "text"];

/// The Outreach proposal kinds over one late dependency cell: `outreach.send`.
#[must_use]
pub fn apply_handlers(late: &LateOutreach) -> Vec<Arc<dyn ApplyHandler>> {
    vec![Arc::new(SendHandler { late: late.clone() })]
}

struct SendHandler {
    late: LateOutreach,
}

fn refused(code: ErrorCode, message: &str) -> ApplyError {
    ApplyError::Refused {
        code,
        message: message.into(),
    }
}

fn invalid(message: &str) -> ApplyError {
    refused(ErrorCode::ValidationFailed, message)
}

fn unbound() -> ApplyError {
    ApplyError::Unknown("Outreach is not wired yet".into())
}

/// The message a proposal carries, with `edits` on top. An edit names one of [`EDITABLE`];
/// anything else is refused.
fn effective(view: &ProposalView, edits: Option<&Value>) -> Result<OutreachSendBody, ApplyError> {
    let mut payload = match &view.payload {
        Value::Object(map) => map.clone(),
        _ => return Err(invalid("the proposal payload is invalid")),
    };
    if let Some(edits) = edits.or(view.edits.as_ref()) {
        let edits: &Map<String, Value> = edits
            .as_object()
            .ok_or_else(|| invalid("reviewer edits must be an object"))?;
        for (field, value) in edits {
            if !EDITABLE.contains(&field.as_str()) {
                return Err(refused(
                    ErrorCode::Forbidden,
                    "a reviewer may edit only the subject, to, cc and text",
                ));
            }
            payload.insert(field.clone(), value.clone());
        }
    }
    let text = |k: &str| {
        payload
            .get(k)
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
    };
    let list = |k: &str| -> Result<Vec<String>, ApplyError> {
        match payload.get(k) {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(v) => serde_json::from_value(v.clone())
                .map_err(|_| invalid("recipients are a list of addresses")),
        }
    };
    let source_ref = match payload.get("source_ref") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            serde_json::from_value(v.clone())
                .map_err(|_| invalid("the proposal's source is invalid"))?,
        ),
    };
    let subject_refs = list("subject_refs")?;
    Ok(OutreachSendBody {
        to: list("to")?,
        cc: list("cc")?,
        subject: text("subject").ok_or_else(|| invalid("the subject is missing"))?,
        body_md: text("text").ok_or_else(|| invalid("the text is missing"))?,
        source_ref,
        subject_refs,
    })
}

impl SendHandler {
    fn service(&self) -> Result<Service, ApplyError> {
        self.late
            .deps()
            .cloned()
            .map(Service::new)
            .ok_or_else(unbound)
    }

    fn mail(view: &ProposalView, edits: Option<&Value>) -> Result<ProposalMail, ApplyError> {
        let draft = view
            .target
            .as_ref()
            .ok_or_else(|| invalid("a draft target is required"))?
            .id;
        Ok(ProposalMail {
            proposal: view.id.as_uuid(),
            proposal_key: view.key.to_string(),
            draft,
            body: effective(view, edits)?,
        })
    }
}

#[async_trait]
impl ApplyHandler for SendHandler {
    fn kind(&self) -> &'static str {
        SEND_KIND
    }

    fn class(&self) -> ProposalClass {
        ProposalClass::OutboundAction
    }

    fn editable(&self) -> bool {
        true
    }

    async fn validate_approval(&self, cx: &Ctx, p: &ProposalView) -> Result<(), ApplyError> {
        let s = self.service()?;
        s.gate(cx).map_err(|e| apply_error(&e))?;
        let me = Service::person(cx).map_err(|e| apply_error(&e))?;
        // The approver sends from their own Gmail: it must be connected and allowed to send.
        s.connection(cx, me.as_uuid())
            .await
            .map_err(|e| apply_error(&e))?;
        // The edits the approver sent are already in `p.edits`.
        let body = effective(p, None)?;
        let problems = check(&body);
        if !problems.is_empty() {
            return Err(apply_error(&OutreachError::Invalid(problems)));
        }
        // A mail written from a CRM person or company needs the CRM at approval: the proposal
        // stays pending and no attempt is spent while the CRM is not enabled (ADR-0115, PL7 Mail).
        // Any other answer of the source check is not this gate's business.
        if let Some(source) = &body.source_ref
            && matches!(source.kind, SourceKind::CrmPerson | SourceKind::CrmCompany)
            && let Err(OutreachError::CrmUnavailable) =
                s.source_info(cx, source, "/source_ref").await
        {
            return Err(apply_error(&OutreachError::CrmUnavailable));
        }
        Ok(())
    }

    async fn validate(
        &self,
        cx: &Ctx,
        p: &ProposalView,
        edits: Option<&Value>,
    ) -> Result<Validated, ApplyError> {
        let s = self.service()?;
        s.gate(cx).map_err(|e| apply_error(&e))?;
        let body = effective(p, edits)?;
        let problems = check(&body);
        if !problems.is_empty() {
            return Err(apply_error(&OutreachError::Invalid(problems)));
        }
        let draft = p
            .target
            .as_ref()
            .ok_or_else(|| invalid("a draft target is required"))?
            .id;
        let mut tx = s.begin(cx).await.map_err(|e| apply_error(&e))?;
        let row = repo::draft_status(&mut tx, draft).await;
        let _ = tx.rollback().await;
        match row {
            // `expired` is what the hourly sweep makes of a draft whose submit crashed before it
            // was marked `proposed`; the proposal being decided exists and its body is in the
            // payload, so it still sends (ADR-0110 "As implemented: ML1b"). A proposal that
            // itself expired never reaches validate.
            Ok(Some(status))
                if matches!(status.as_str(), "pending_submit" | "proposed" | "expired") => {}
            Ok(_) => return Err(refused(ErrorCode::NotFound, "the draft is not open")),
            Err(error) => {
                tracing::error!(%error, "outreach validate: the draft could not be read");
                return Err(ApplyError::Unknown("the draft could not be read".into()));
            }
        }
        Ok(Validated {
            version: None,
            fields: Vec::new(),
            field_classes: Vec::new(),
            current: Map::new(),
            // Mail is never sent without a person, whatever the proposer's policy says.
            policy_floor: Some(PolicyFloor::Review),
            acl: None,
        })
    }

    async fn apply(&self, cx: &Ctx, call: &ApplyCall<'_>) -> Result<Applied, ApplyError> {
        let s = self.service()?;
        let mail = Self::mail(call.view, call.edits)?;
        s.apply_send(cx, &mail, call.attempt).await
    }

    async fn revert(&self, _cx: &Ctx, _call: &RevertCall<'_>) -> Result<Reverted, ApplyError> {
        Err(ApplyError::Unsupported)
    }

    async fn settle(
        &self,
        proposal_id: ProposalId,
        op: Operation,
        through: wrapt_shell_api::Attempt,
    ) -> Result<Settled, SettleError> {
        if op != Operation::Apply {
            return Err(SettleError("a mail send has no revert".into()));
        }
        let s = self
            .service()
            .map_err(|_| SettleError("Outreach is not wired yet".into()))?;
        s.settle_send(proposal_id, through).await
    }

    async fn render_diff(&self, cx: &Ctx, p: &ProposalView) -> Result<DiffDoc, ApplyError> {
        let body = effective(p, None)?;
        // The would-be sender is the viewer's own Gmail connection: unknown (`None`) when email
        // is not enabled for them.
        let mut sender = None;
        if let Ok(s) = self.service()
            && let Ok(me) = Service::person(cx)
            && let Ok(connection) = s.connection(cx, me.as_uuid()).await
        {
            let name = s
                .deps
                .identity
                .display_names(cx, &[me])
                .await
                .ok()
                .and_then(|names| names.get(&me).map(|b| b.display_name.clone()))
                .unwrap_or_default();
            sender = Some(DiffSender {
                name,
                address: connection.address,
            });
        }
        Ok(DiffDoc::OutboundAction {
            channel: "email".to_owned(),
            text: body.body_md,
            limit: None,
            send_at: None,
            recipients: Some(body.to),
            cc: (!body.cc.is_empty()).then_some(body.cc),
            subject: Some(body.subject),
            sender,
        })
    }
}
