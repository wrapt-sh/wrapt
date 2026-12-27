//! The send of an approved `outreach.send` proposal (addendum 2.7, plan Task 11): the same claim
//! and the same Gmail boundary as a person's Send click, keyed `proposal:<id>`, under the C8
//! apply ledger (`outreach.apply_ledger`).
//!
//! The provider call cannot sit inside a database transaction, so the ledger row is locked in
//! the transaction that writes the claim (fence check, replay of a recorded result) and again in
//! the one that records the outcome. A `sent` claim and the ledger result are written together;
//! `settle` locks the same row, so it cannot interleave with either.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::principal::{DataClass, DataClassSet};
use wrapt_core::{Ctx, ErrorCode, Timestamp};
use wrapt_db::Tx;
use wrapt_graph::EntityMetaPatch;
use wrapt_integrations_api::{MailContext, MailSendError, OutboundEmail};
use wrapt_outreach_api::{OutreachError, OutreachSendBody, SendErrorCode, SourceInfo, SourceRef};
use wrapt_shell_api::{Applied, ApplyError, Attempt, ProposalId, SettleError, Settled};

use super::validate::{check, fingerprint, subject_kind};
use super::{IN_FLIGHT_SECONDS, Service};
use crate::apply::ledger;
use crate::fence;
use crate::repo::{self, NewClaim, Reopen, SendRow};

/// The ledger operation of a send.
pub(crate) const OP: &str = "apply";

/// The claim key of a proposal's send.
#[must_use]
pub(crate) fn claim_key(proposal: Uuid) -> String {
    format!("proposal:{proposal}")
}

/// What an approved proposal sends.
pub(crate) struct ProposalMail {
    /// The proposal id.
    pub(crate) proposal: Uuid,
    /// Its human key (`PC-n`).
    pub(crate) proposal_key: String,
    /// The draft entity it targets.
    pub(crate) draft: Uuid,
    /// The effective message: the proposal's, with the approver's edits on top.
    pub(crate) body: OutreachSendBody,
}

fn refused(code: ErrorCode, message: &str) -> ApplyError {
    ApplyError::Refused {
        code,
        message: message.into(),
    }
}

fn declined(reason: &str, message: &str) -> ApplyError {
    ApplyError::Declined {
        reason: reason.into(),
        message: message.into(),
    }
}

fn unknown(why: &str) -> ApplyError {
    ApplyError::Unknown(why.into())
}

/// A service failure before anything was sent, as the handler reports it.
pub(crate) fn apply_error(error: &OutreachError) -> ApplyError {
    match error {
        OutreachError::NotFound => refused(ErrorCode::NotFound, "the source cannot be read"),
        OutreachError::Forbidden | OutreachError::PrincipalNotAllowed => refused(
            ErrorCode::Forbidden,
            "only a signed-in person may send mail",
        ),
        OutreachError::Invalid(problems) => {
            let codes: Vec<&str> = problems.iter().map(|p| p.code.as_str()).collect();
            refused(
                ErrorCode::ValidationFailed,
                &format!("the message is not valid: {}", codes.join(", ")),
            )
        }
        OutreachError::MailNotEnabled => {
            declined("mail_not_enabled", "Connect Gmail and allow sending first.")
        }
        OutreachError::ReconnectNeeded => {
            declined("reconnect_needed", "Reconnect Google to send mail.")
        }
        OutreachError::Disabled => declined("mail_disabled", "Mail is turned off."),
        OutreachError::CrmUnavailable => declined(
            "crm_unavailable",
            "The CRM is not enabled; enable it to send this mail.",
        ),
        OutreachError::Project(code) => refused(*code, "the project does not allow this"),
        OutreachError::InFlight
        | OutreachError::IdempotencyKeyReused
        | OutreachError::Unavailable
        | OutreachError::NotImplemented => unknown("the mail service could not confirm the send"),
    }
}

fn parse_applied(value: Value) -> Result<Applied, ApplyError> {
    serde_json::from_value(value).map_err(|_| unknown("the recorded result is unreadable"))
}

/// A database failure before COMMIT of a call that has not sent anything: never certain, as a
/// failed COMMIT cannot be told apart.
fn db_unknown<E: std::fmt::Display>(error: E) -> ApplyError {
    tracing::error!(%error, "outreach apply: the database failed");
    unknown("the Outreach store could not confirm the send")
}

fn settle_failed<E: std::fmt::Display>(error: E) -> SettleError {
    tracing::error!(%error, "outreach settle: the database failed");
    SettleError("the Outreach store is unavailable".into())
}

impl Service {
    /// A plain read of the recorded result: a replay returns what was done, whatever changed
    /// since (obligation 1).
    pub(crate) async fn recorded_result(
        &self,
        cx: &Ctx,
        proposal: Uuid,
    ) -> Result<Option<Applied>, ApplyError> {
        let mut tx = self.begin_read(cx).await.map_err(|e| db_unknown(&e))?;
        let found = ledger::recorded(&mut tx, proposal, OP).await;
        let _ = tx.rollback().await;
        found.map_err(db_unknown)?.map(parse_applied).transpose()
    }

    /// The source checks of a message, as the caller, plus the facts the claim stores.
    async fn mail_sources(
        &self,
        cx: &Ctx,
        body: &OutreachSendBody,
    ) -> Result<SourceInfo, ApplyError> {
        let mut info = SourceInfo::default();
        if let Some(source) = &body.source_ref {
            info = self
                .source_info(cx, source, "/source_ref")
                .await
                .map_err(|e| apply_error(&e))?;
        }
        let mut seen = std::collections::BTreeSet::new();
        for (i, key) in body.subject_refs.iter().enumerate() {
            let Some(kind) = subject_kind(key) else {
                continue;
            };
            if seen.insert(key.as_str()) {
                let subject = SourceRef {
                    kind,
                    reference: key.clone(),
                };
                self.source_info(cx, &subject, &format!("/subject_refs/{i}"))
                    .await
                    .map_err(|e| apply_error(&e))?;
            }
        }
        Ok(info)
    }

    /// Writes `status` on the draft and its chip, while the draft is open.
    pub(crate) async fn close_draft(
        &self,
        tx: &mut Tx,
        draft: Uuid,
        status: &str,
        at: Timestamp,
    ) -> Result<(), OutreachError> {
        let closed = repo::draft_close(tx, draft, status, at)
            .await
            .map_err(super::unavailable)?;
        if closed {
            self.deps
                .graph
                .update_entity(
                    tx,
                    draft,
                    EntityMetaPatch {
                        chip_state: Some(Some(status.to_owned())),
                        ..Default::default()
                    },
                )
                .await
                .map_err(super::unavailable)?;
        }
        Ok(())
    }

    /// Records the result of a `sent` claim in the ledger and closes the draft, in `tx`, which
    /// holds the ledger row. Returns what was recorded.
    async fn finalize(
        &self,
        tx: &mut Tx,
        proposal: Uuid,
        row: &SendRow,
        draft: Option<Uuid>,
    ) -> Result<Applied, OutreachError> {
        let at = row.sent_at.unwrap_or(row.created_at);
        let applied = Applied {
            version: None,
            created_ref: None,
            created_id: None,
            at,
            inverse: json!({"send_request": row.id}),
        };
        let value = serde_json::to_value(&applied).map_err(super::unavailable)?;
        ledger::record(tx, proposal, OP, &value)
            .await
            .map_err(super::unavailable)?;
        if let Some(draft) = draft {
            self.close_draft(tx, draft, "sent", at).await?;
        }
        Ok(applied)
    }

    /// The commit of a finalized `sent` claim, returning the result.
    async fn finalize_committed(
        &self,
        cx: &Ctx,
        proposal: Uuid,
        row: &SendRow,
        draft: Option<Uuid>,
    ) -> Result<Applied, ApplyError> {
        let mut tx = self.begin(cx).await.map_err(|e| db_unknown(&e))?;
        let (_, result) = ledger::lock(&mut tx, proposal, OP)
            .await
            .map_err(db_unknown)?;
        if let Some(value) = result {
            let _ = tx.rollback().await;
            return parse_applied(value);
        }
        let applied = self
            .finalize(&mut tx, proposal, row, draft)
            .await
            .map_err(|e| db_unknown(&e))?;
        tx.commit().await.map_err(db_unknown)?;
        Ok(applied)
    }

    fn email(
        body: &OutreachSendBody,
        info: &SourceInfo,
        readers: Vec<Uuid>,
        proposal_key: &str,
    ) -> OutboundEmail {
        let mut classes = DataClassSet::empty();
        for class in &info.data_classes {
            if let Ok(c) = class.parse::<DataClass>() {
                classes.insert(c);
            }
        }
        OutboundEmail {
            to: body.to.clone(),
            cc: body.cc.clone(),
            subject: body.subject.clone(),
            body_md: body.body_md.clone(),
            context: MailContext {
                proposal_ref: Some(proposal_key.to_owned()),
                source_ref: body
                    .source_ref
                    .as_ref()
                    .map(|s| json!({"kind": s.kind.as_str(), "ref": s.reference})),
                subject_refs: body.subject_refs.clone(),
                readers,
                data_classes: classes,
            },
        }
    }

    /// Applies one approved proposal as the approver (addendum 2.7).
    pub(crate) async fn apply_send(
        &self,
        cx: &Ctx,
        m: &ProposalMail,
        attempt: Attempt,
    ) -> Result<Applied, ApplyError> {
        let id = m.proposal;
        // Obligation 1: a recorded result comes back before any authorization or fence check.
        if let Some(done) = self.recorded_result(cx, id).await? {
            return Ok(done);
        }
        // Obligation 3: authorization on every fresh call.
        self.gate(cx).map_err(|e| apply_error(&e))?;
        let sender = Self::person(cx).map_err(|e| apply_error(&e))?;
        let problems = check(&m.body);
        if !problems.is_empty() {
            return Err(apply_error(&OutreachError::Invalid(problems)));
        }
        let info = self.mail_sources(cx, &m.body).await?;
        let connection = self
            .connection(cx, sender.as_uuid())
            .await
            .map_err(|e| apply_error(&e))?;
        let readers = self
            .readers(cx, &info, sender.as_uuid())
            .await
            .map_err(|e| apply_error(&e))?;
        let name = self
            .deps
            .identity
            .display_names(cx, &[sender])
            .await
            .map_err(db_unknown)?
            .get(&sender)
            .map(|p| p.display_name.clone())
            .unwrap_or_default();

        let key = claim_key(id);
        let print = fingerprint(&m.body);
        let now = cx.now();
        let through = i64::try_from(attempt.0).unwrap_or(i64::MAX);

        // The claim, the provider call and the outcome sit inside the fence hold: a purge waits
        // for the send to be recorded, and a send that starts after the fence was set never
        // reaches Gmail.
        let hold = fence::hold(&self.deps.db, cx)
            .await
            .map_err(|e| db_unknown(&e))?
            .ok_or_else(|| apply_error(&OutreachError::Unavailable))?;
        // The claim: committed before the provider call, under the ledger lock.
        let mut tx = self
            .begin_with(cx, Some(&hold))
            .await
            .map_err(|e| db_unknown(&e))?;
        let (fenced, result) = ledger::lock(&mut tx, id, OP).await.map_err(db_unknown)?;
        if let Some(value) = result {
            let _ = tx.rollback().await;
            return parse_applied(value);
        }
        if through <= fenced {
            let _ = tx.rollback().await;
            return Err(ApplyError::Fenced);
        }
        let claim = match repo::by_key(&mut tx, &key).await.map_err(db_unknown)? {
            None => {
                let claim = Uuid::now_v7();
                // The request belongs to the draft's project.
                let project = repo::draft_project(&mut tx, m.draft)
                    .await
                    .map_err(db_unknown)?
                    .unwrap_or(wrapt_projects_api::DEFAULT_PROJECT_ID);
                // A draft left pending in a project archived since is not sent.
                if let Err(e) = self.writable(project).await {
                    let _ = tx.rollback().await;
                    return Err(apply_error(&e));
                }
                let source_kind = m.body.source_ref.as_ref().map(|s| s.kind.as_str());
                let source_ref = m.body.source_ref.as_ref().map(|s| s.reference.as_str());
                let claimed = repo::insert_claim(
                    &mut tx,
                    &NewClaim {
                        id: claim,
                        sender: sender.as_uuid(),
                        connection: connection.id,
                        key: &key,
                        fingerprint: &print,
                        to: &m.body.to,
                        cc: &m.body.cc,
                        subject: &m.body.subject,
                        source_kind,
                        source_ref,
                        campaign_ref: info.campaign_ref.as_deref(),
                        subject_refs: &m.body.subject_refs,
                        visibility_ref: info.visibility_ref.as_deref(),
                        visibility_entity_id: info.visibility_entity_id,
                        data_classes: &info.data_classes,
                        sender_name: &name,
                        sender_address: &connection.address,
                        proposal_ref: Some(&m.proposal_key),
                        project,
                        at: now,
                    },
                )
                .await
                .map_err(db_unknown)?;
                if !claimed {
                    let _ = tx.rollback().await;
                    return Err(unknown("the claim moved concurrently"));
                }
                claim
            }
            Some(row) => match (row.status.as_str(), row.error_code.as_deref()) {
                ("sent", _) => {
                    // The sweeper recovered it from the receipt; record what it found.
                    let applied = self
                        .finalize(&mut tx, id, &row, Some(m.draft))
                        .await
                        .map_err(|e| db_unknown(&e))?;
                    tx.commit().await.map_err(db_unknown)?;
                    return Ok(applied);
                }
                ("failed", Some("unknown_outcome")) => {
                    let _ = tx.rollback().await;
                    return Err(unknown("the earlier send may have gone out"));
                }
                ("failed", _) => {
                    let reopened = repo::reopen_claim(
                        &mut tx,
                        &Reopen {
                            id: row.id,
                            sender: sender.as_uuid(),
                            connection: connection.id,
                            fingerprint: &print,
                            to: &m.body.to,
                            cc: &m.body.cc,
                            subject: &m.body.subject,
                            sender_name: &name,
                            sender_address: &connection.address,
                            at: now,
                        },
                    )
                    .await
                    .map_err(db_unknown)?;
                    if !reopened {
                        let _ = tx.rollback().await;
                        return Err(unknown("the claim moved concurrently"));
                    }
                    row.id
                }
                _ => {
                    let age = now.as_jiff().as_second() - row.created_at.as_jiff().as_second();
                    let _ = tx.rollback().await;
                    // The recovery below opens fenced transactions of its own.
                    let _ = hold.release().await;
                    if age < IN_FLIGHT_SECONDS {
                        return Err(unknown("the send is still in flight"));
                    }
                    // Past the window: a committed receipt makes it sent, else unknown_outcome.
                    let recovered = self.recover(row).await.map_err(|e| apply_error(&e))?;
                    return if recovered.status == "sent" {
                        self.finalize_committed(cx, id, &recovered, Some(m.draft))
                            .await
                    } else {
                        Err(unknown("the earlier send may have gone out"))
                    };
                }
            },
        };
        repo::draft_attach(
            &mut tx,
            m.draft,
            claim,
            &repo::Message {
                to: &m.body.to,
                cc: &m.body.cc,
                subject: &m.body.subject,
                body_md: &m.body.body_md,
            },
            now,
        )
        .await
        .map_err(db_unknown)?;
        tx.commit().await.map_err(db_unknown)?;

        let email = Self::email(&m.body, &info, readers, &m.proposal_key);
        let sent = self.deps.mail.send(cx, sender.as_uuid(), email, &key).await;
        match sent {
            Ok(receipt) => {
                let thread = receipt
                    .detail
                    .get("thread_id")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                let applied = self
                    .record_sent(
                        cx,
                        m,
                        claim,
                        receipt.external_id.as_deref(),
                        thread.as_deref(),
                        &hold,
                    )
                    .await;
                let _ = hold.release().await;
                applied
            }
            Err(error) => {
                let failed = self.after_failure(cx, claim, error, &hold).await;
                let _ = hold.release().await;
                Err(failed)
            }
        }
    }

    /// The provider accepted the message: `sent`, the ledger result and the draft, together.
    async fn record_sent(
        &self,
        cx: &Ctx,
        m: &ProposalMail,
        claim: Uuid,
        message: Option<&str>,
        thread: Option<&str>,
        hold: &fence::Hold,
    ) -> Result<Applied, ApplyError> {
        let id = m.proposal;
        let mut tx = self
            .begin_with(cx, Some(hold))
            .await
            .map_err(|e| db_unknown(&e))?;
        let (_, result) = ledger::lock(&mut tx, id, OP).await.map_err(db_unknown)?;
        if let Some(value) = result {
            let _ = tx.rollback().await;
            return parse_applied(value);
        }
        let at = self.deps.clock.now();
        let changed = repo::mark_sent(&mut tx, claim, None, message, thread, at)
            .await
            .map_err(db_unknown)?;
        let row = repo::by_id(&mut tx, claim)
            .await
            .map_err(db_unknown)?
            .ok_or_else(|| unknown("the claim vanished"))?;
        if row.status != "sent" {
            // The claim was declared lost while the provider answered; settle decides.
            let _ = tx.rollback().await;
            return Err(unknown("the claim was settled before the answer arrived"));
        }
        if changed {
            Self::audit_row(
                &mut tx,
                &row,
                "outreach.message.sent",
                wrapt_events::audit::AuditOutcome::Success,
            )
            .await
            .map_err(|e| db_unknown(&e))?;
        }
        let applied = self
            .finalize(&mut tx, id, &row, Some(m.draft))
            .await
            .map_err(|e| db_unknown(&e))?;
        tx.commit().await.map_err(db_unknown)?;
        Ok(applied)
    }

    /// A failed provider call, as the apply error it is. A certain failure leaves a reusable
    /// `failed` claim; anything else is `unknown_outcome` and never retried.
    async fn after_failure(
        &self,
        cx: &Ctx,
        claim: Uuid,
        error: MailSendError,
        hold: &fence::Hold,
    ) -> ApplyError {
        let now = self.deps.clock.now();
        let (code, certain) = match &error {
            MailSendError::NotEnabled | MailSendError::NeedsReauth => {
                (SendErrorCode::MailNotEnabled, true)
            }
            MailSendError::Forbidden | MailSendError::Invalid(_) | MailSendError::Rejected => {
                (SendErrorCode::ProviderRejected, true)
            }
            MailSendError::RateLimited { .. } => (SendErrorCode::RateLimited, true),
            MailSendError::Transient => (SendErrorCode::Transient, true),
            _ => (SendErrorCode::UnknownOutcome, false),
        };
        // A claim that cannot be marked stays `sending`: later it is recovered from the receipt
        // or becomes `unknown_outcome`, which is the safe side.
        if let Err(e) = self.finish_failed(cx, claim, code, now, Some(hold)).await {
            tracing::warn!(error = %e, "outreach apply: the failed claim could not be marked");
        }
        if !certain {
            return unknown("the provider may have accepted the message");
        }
        match error {
            MailSendError::NotEnabled => apply_error(&OutreachError::MailNotEnabled),
            MailSendError::NeedsReauth => apply_error(&OutreachError::ReconnectNeeded),
            MailSendError::Forbidden => apply_error(&OutreachError::PrincipalNotAllowed),
            MailSendError::Invalid(why) => refused(
                ErrorCode::ValidationFailed,
                &format!("the message is not valid: {}", why.code()),
            ),
            MailSendError::RateLimited { .. } => {
                declined("rate_limited", "Gmail's sending limit was reached.")
            }
            MailSendError::Transient => {
                declined("transient", "Gmail could not take the message just now.")
            }
            _ => declined("provider_rejected", "Gmail refused the message."),
        }
    }

    /// Obligation 1 for settle: the recorded result, or a durably raised fence (addendum 2.7,
    /// review answer M1). Never `NotApplied` for `unknown_outcome`.
    pub(crate) async fn settle_send(
        &self,
        proposal: ProposalId,
        through: Attempt,
    ) -> Result<Settled, SettleError> {
        let system = Ctx::system("outreach.settle", self.deps.clock.clone());
        let id = proposal.as_uuid();
        let key = claim_key(id);
        let through = i64::try_from(through.0).unwrap_or(i64::MAX);
        for _ in 0..2 {
            let mut tx = self.begin(&system).await.map_err(settle_failed)?;
            let (_, result) = ledger::lock(&mut tx, id, OP).await.map_err(settle_failed)?;
            if let Some(value) = result {
                let _ = tx.rollback().await;
                let applied = serde_json::from_value(value).map_err(settle_failed)?;
                return Ok(Settled::Applied(applied));
            }
            let claim = repo::by_key(&mut tx, &key).await.map_err(settle_failed)?;
            let Some(row) = claim else {
                ledger::fence(&mut tx, id, OP, through)
                    .await
                    .map_err(settle_failed)?;
                tx.commit().await.map_err(settle_failed)?;
                return Ok(Settled::NotApplied);
            };
            match (row.status.as_str(), row.error_code.as_deref()) {
                ("sent", _) => {
                    let draft = repo::draft_of_request(&mut tx, row.id)
                        .await
                        .map_err(settle_failed)?;
                    let applied = self
                        .finalize(&mut tx, id, &row, draft)
                        .await
                        .map_err(settle_failed)?;
                    tx.commit().await.map_err(settle_failed)?;
                    return Ok(Settled::Applied(applied));
                }
                ("failed", Some("unknown_outcome")) => {
                    let _ = tx.rollback().await;
                    return Ok(Settled::Uncertain);
                }
                ("failed", _) => {
                    // A certain failure: nothing went out and nothing will. Fence first, so an
                    // attempt that is still on its way is refused.
                    ledger::fence(&mut tx, id, OP, through)
                        .await
                        .map_err(settle_failed)?;
                    tx.commit().await.map_err(settle_failed)?;
                    return Ok(Settled::NotApplied);
                }
                _ => {
                    let age = self.deps.clock.now().as_jiff().as_second()
                        - row.created_at.as_jiff().as_second();
                    let _ = tx.rollback().await;
                    if age < IN_FLIGHT_SECONDS {
                        return Err(SettleError("the send is still in flight".into()));
                    }
                    self.recover(row).await.map_err(settle_failed)?;
                }
            }
        }
        Err(SettleError("the claim kept moving".into()))
    }
}
