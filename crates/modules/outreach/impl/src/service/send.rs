//! A person's Send click (plan `2026-11-03-mail-backend.md` section 3.2, addendum sections 2.5
//! and 2.6, review answers M1 to M3).
//!
//! The durable `sending` claim is committed **before** the provider call, so a crash or a lost
//! answer can never turn into a second mail: nothing here retries a claim, and a claim that is
//! neither `sent` nor certainly failed becomes `unknown_outcome`.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::principal::{DataClass, DataClassSet};
use wrapt_core::{Ctx, Timestamp};
use wrapt_events::audit::{AuditCategory, AuditDraft, AuditOutcome, record};
use wrapt_integrations_api::{
    ActionReceiptRecord, EmailState, MailContext, MailSendError, OutboundEmail, ScopeKind,
    receipt_key,
};
use wrapt_outreach_api::{
    OutreachError, OutreachSendBody, SendErrorCode, SendOutcome, SourceError, SourceInfo,
    SourceRef, codes,
};

use super::read::dto;
use super::validate::{check, domains, fingerprint, server_key, subject_kind};
use super::{IN_FLIGHT_SECONDS, Service, unavailable};
use crate::fence;
use crate::repo::{self, NewClaim, SendRow};

/// What the sender's Google connection says before a message is claimed.
pub(crate) struct Connection {
    pub(crate) id: Uuid,
    pub(crate) address: String,
}

fn key_error(key: &str) -> Option<OutreachError> {
    let ok = (1..=64).contains(&key.len()) && key.bytes().all(|b| (0x21..=0x7e).contains(&b));
    (!ok).then(|| {
        OutreachError::invalid(
            "/idempotency_key",
            "invalid_value",
            "The Idempotency-Key is 1 to 64 visible characters.",
        )
    })
}

impl Service {
    pub(crate) async fn source_info(
        &self,
        cx: &Ctx,
        source: &SourceRef,
        pointer: &str,
    ) -> Result<SourceInfo, OutreachError> {
        self.deps
            .sources
            .check(cx, source)
            .await
            .map_err(|e| match e {
                SourceError::NotFound => OutreachError::NotFound,
                SourceError::Forbidden => OutreachError::invalid(
                    pointer,
                    codes::SOURCE_FORBIDDEN,
                    "This source cannot be used for a mail.",
                ),
                SourceError::Unavailable => OutreachError::Unavailable,
                SourceError::CrmUnavailable => OutreachError::CrmUnavailable,
            })
    }

    /// The caller's own Google connection and whether it can send.
    pub(crate) async fn connection(
        &self,
        cx: &Ctx,
        sender: Uuid,
    ) -> Result<Connection, OutreachError> {
        let all = self
            .deps
            .connections
            .list_connections(cx)
            .await
            .map_err(unavailable)?;
        let mine = all.into_iter().find(|c| {
            c.provider == "google"
                && c.scope_kind == ScopeKind::User
                && c.owner.as_ref().is_some_and(|o| o.id.as_uuid() == sender)
        });
        let Some(c) = mine else {
            return Err(OutreachError::MailNotEnabled);
        };
        match c.email.map(|e| e.state) {
            Some(EmailState::Enabled) => Ok(Connection {
                id: c.id.as_uuid(),
                address: c.display_name,
            }),
            Some(EmailState::ReconnectNeeded) => Err(OutreachError::ReconnectNeeded),
            _ => Err(OutreachError::MailNotEnabled),
        }
    }

    /// The people besides the sender who may read the source, so the action event is restricted
    /// to them (review answer B1).
    pub(crate) async fn readers(
        &self,
        cx: &Ctx,
        info: &SourceInfo,
        sender: Uuid,
    ) -> Result<Vec<Uuid>, OutreachError> {
        let Some(entity) = info.visibility_entity_id else {
            return Ok(Vec::new());
        };
        let mut tx = self.begin_read(cx).await?;
        let found = self
            .deps
            .graph
            .entity_acl_any(&mut tx, &[entity])
            .await
            .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        Ok(found
            .get(&entity)
            .filter(|e| e.acl.visibility == wrapt_authz::Visibility::Restricted)
            .map(|e| {
                e.acl
                    .principals
                    .iter()
                    .copied()
                    .filter(|p| *p != sender)
                    .collect()
            })
            .unwrap_or_default())
    }

    pub(crate) async fn audit_row(
        tx: &mut wrapt_db::Tx,
        row: &SendRow,
        action: &str,
        outcome: AuditOutcome,
    ) -> Result<(), OutreachError> {
        let details = json!({
            "request": row.id.to_string(),
            "sender": row.sender_user_id.to_string(),
            "domains": domains(&row.to, &row.cc),
            "error_code": row.error_code,
        });
        let drafted = AuditDraft::new(AuditCategory::DomainWrite, action, outcome).details(details);
        // A failed statement aborts the transaction: the error must not be swallowed, or the
        // commit would roll back after the caller reported the new state (ADR-0110 section 5).
        record(tx, drafted).await.map(|_| ()).map_err(unavailable)
    }

    /// `sending` to `sent`; the audit entry is written with it. Returns the row as stored.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn finish_sent(
        &self,
        cx: &Ctx,
        id: Uuid,
        receipt: Option<&str>,
        message: Option<&str>,
        thread: Option<&str>,
        at: Timestamp,
        hold: Option<&fence::Hold>,
    ) -> Result<SendRow, OutreachError> {
        let mut tx = self.begin_with(cx, hold).await?;
        let changed = repo::mark_sent(&mut tx, id, receipt, message, thread, at)
            .await
            .map_err(unavailable)?;
        let row = repo::by_id(&mut tx, id)
            .await
            .map_err(unavailable)?
            .ok_or(OutreachError::NotFound)?;
        if changed {
            Self::audit_row(
                &mut tx,
                &row,
                "outreach.message.sent",
                AuditOutcome::Success,
            )
            .await?;
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(row)
    }

    /// `sending` to `failed` with a code; audited.
    pub(crate) async fn finish_failed(
        &self,
        cx: &Ctx,
        id: Uuid,
        code: SendErrorCode,
        at: Timestamp,
        hold: Option<&fence::Hold>,
    ) -> Result<SendRow, OutreachError> {
        let mut tx = self.begin_with(cx, hold).await?;
        let changed = repo::mark_failed(&mut tx, id, code.as_str(), at)
            .await
            .map_err(unavailable)?;
        let row = repo::by_id(&mut tx, id)
            .await
            .map_err(unavailable)?
            .ok_or(OutreachError::NotFound)?;
        if changed {
            Self::audit_row(
                &mut tx,
                &row,
                "outreach.message.failed",
                AuditOutcome::Failed,
            )
            .await?;
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(row)
    }

    /// Nothing was sent: the claim goes, and the person is told why (answer M3). The delete runs in
    /// the hold's transaction (the claim is committed already), so the hold is released here to
    /// commit it; a hold that was only dropped would roll the delete back.
    async fn refuse(
        &self,
        cx: &Ctx,
        id: Uuid,
        error: OutreachError,
        hold: fence::Hold,
    ) -> OutreachError {
        let removed = async {
            let mut tx = self.begin_with(cx, Some(&hold)).await?;
            repo::delete_claim(&mut tx, id).await.map_err(unavailable)?;
            tx.commit().await.map_err(unavailable)
        }
        .await;
        let released = hold.release().await;
        match removed.and(released) {
            Ok(()) => error,
            Err(e) => e,
        }
    }

    /// A `sending` claim past the in-flight window: a committed receipt makes it `sent`, anything
    /// else `unknown_outcome`. Never retried (answer M2). The row as it is afterwards.
    pub(crate) async fn recover(&self, row: SendRow) -> Result<SendRow, OutreachError> {
        let system = Ctx::system("outreach.recover", self.deps.clock.clone());
        let receipt = self.receipt_of(&system, &row).await?;
        let now = self.deps.clock.now();
        match receipt {
            Some(r) => {
                self.finish_sent(
                    &system,
                    row.id,
                    Some(&r.id.to_string()),
                    r.external_id.as_deref(),
                    r.thread_id.as_deref(),
                    r.created_at,
                    None,
                )
                .await
            }
            None => {
                self.finish_failed(&system, row.id, SendErrorCode::UnknownOutcome, now, None)
                    .await
            }
        }
    }

    async fn receipt_of(
        &self,
        system: &Ctx,
        row: &SendRow,
    ) -> Result<Option<ActionReceiptRecord>, OutreachError> {
        let Some(connection) = row.connection_id else {
            return Ok(None);
        };
        let key = receipt_key(
            wrapt_integrations_api::ConnectionId::from_uuid(connection),
            &row.key,
        );
        self.deps
            .receipts
            .action_receipt(system, &key)
            .await
            .map_err(unavailable)
    }

    /// An existing claim under the key: the same message, or a refusal.
    async fn existing(&self, row: SendRow, print: &str) -> Result<SendOutcome, OutreachError> {
        if row.fingerprint != print {
            return Err(OutreachError::IdempotencyKeyReused);
        }
        let row = if row.status == "sending" {
            let age =
                self.deps.clock.now().as_jiff().as_second() - row.created_at.as_jiff().as_second();
            if age < IN_FLIGHT_SECONDS {
                return Err(OutreachError::InFlight);
            }
            self.recover(row).await?
        } else {
            row
        };
        Ok(SendOutcome {
            request: dto(&row)?,
            replayed: true,
        })
    }

    pub(crate) async fn send_in(
        &self,
        cx: &Ctx,
        header_key: &str,
        body: OutreachSendBody,
    ) -> Result<SendOutcome, OutreachError> {
        self.gate(cx)?;
        let sender = Self::person(cx)?;
        if let Some(error) = key_error(header_key) {
            return Err(error);
        }
        let problems = check(&body);
        if !problems.is_empty() {
            return Err(OutreachError::Invalid(problems));
        }
        // Authorization comes before any stored result is returned: the sources are read as the
        // caller on every call, a replay included.
        let mut info = SourceInfo::default();
        if let Some(source) = &body.source_ref {
            info = self.source_info(cx, source, "/source_ref").await?;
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
                    .await?;
            }
        }

        let key = server_key(sender.as_uuid(), header_key);
        let print = fingerprint(&body);
        let mut tx = self.begin_read(cx).await?;
        let known = repo::by_key(&mut tx, &key).await.map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        if let Some(row) = known {
            return self.existing(row, &print).await;
        }

        let project = self.row_project(cx, &info, true).await?;
        let connection = self.connection(cx, sender.as_uuid()).await?;
        let readers = self.readers(cx, &info, sender.as_uuid()).await?;
        let name = self
            .deps
            .identity
            .display_names(cx, &[sender])
            .await
            .map_err(unavailable)?
            .get(&sender)
            .map(|p| p.display_name.clone())
            .unwrap_or_default();

        let id = Uuid::now_v7();
        let now = cx.now();
        let source_kind = body.source_ref.as_ref().map(|s| s.kind.as_str());
        let source_ref = body.source_ref.as_ref().map(|s| s.reference.as_str());
        // The provider call and the outcome sit inside the fence hold: a purge waits for the send
        // to be recorded, and a send that starts after the fence was set never reaches Gmail. The
        // claim is committed in its own short transaction (a second Mail-pool connection) before
        // the call, so it is durable if the process dies while Gmail has the message.
        let hold = fence::hold(&self.deps.db, cx)
            .await?
            .ok_or(OutreachError::Unavailable)?;
        let mut tx = fence::claim_tx(&self.deps.db, cx, &hold).await?;
        let claimed = repo::insert_claim(
            &mut tx,
            &NewClaim {
                id,
                sender: sender.as_uuid(),
                connection: connection.id,
                key: &key,
                fingerprint: &print,
                to: &body.to,
                cc: &body.cc,
                subject: &body.subject,
                source_kind,
                source_ref,
                campaign_ref: info.campaign_ref.as_deref(),
                subject_refs: &body.subject_refs,
                visibility_ref: info.visibility_ref.as_deref(),
                visibility_entity_id: info.visibility_entity_id,
                data_classes: &info.data_classes,
                sender_name: &name,
                sender_address: &connection.address,
                proposal_ref: None,
                project,
                at: now,
            },
        )
        .await
        .map_err(unavailable)?;
        if !claimed {
            // A concurrent request claimed the key first: answer as a replay of it.
            let row = repo::by_key(&mut tx, &key)
                .await
                .map_err(unavailable)?
                .ok_or_else(|| unavailable("claim vanished"))?;
            tx.rollback().await.map_err(unavailable)?;
            hold.release().await?;
            return self.existing(row, &print).await;
        }
        tx.commit().await.map_err(unavailable)?;

        let mut classes = DataClassSet::empty();
        for class in &info.data_classes {
            if let Ok(c) = class.parse::<DataClass>() {
                classes.insert(c);
            }
        }
        let email = OutboundEmail {
            to: body.to.clone(),
            cc: body.cc.clone(),
            subject: body.subject.clone(),
            body_md: body.body_md.clone(),
            context: MailContext {
                proposal_ref: None,
                source_ref: body
                    .source_ref
                    .as_ref()
                    .map(|s| json!({"kind": s.kind.as_str(), "ref": s.reference})),
                subject_refs: body.subject_refs.clone(),
                readers,
                data_classes: classes,
            },
        };
        let sent = self.deps.mail.send(cx, sender.as_uuid(), email, &key).await;
        let row = match sent {
            Ok(receipt) => {
                let thread = receipt
                    .detail
                    .get("thread_id")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                self.finish_sent(
                    cx,
                    id,
                    None,
                    receipt.external_id.as_deref(),
                    thread.as_deref(),
                    self.deps.clock.now(),
                    Some(&hold),
                )
                .await?
            }
            Err(MailSendError::NotEnabled) => {
                return Err(self
                    .refuse(cx, id, OutreachError::MailNotEnabled, hold)
                    .await);
            }
            Err(MailSendError::NeedsReauth) => {
                return Err(self
                    .refuse(cx, id, OutreachError::ReconnectNeeded, hold)
                    .await);
            }
            Err(MailSendError::Forbidden) => {
                return Err(self
                    .refuse(cx, id, OutreachError::PrincipalNotAllowed, hold)
                    .await);
            }
            Err(MailSendError::Invalid(why)) => {
                let error =
                    OutreachError::invalid("/body", why.code(), "The message is not valid.");
                return Err(self.refuse(cx, id, error, hold).await);
            }
            Err(MailSendError::Rejected) => {
                self.finish_failed(
                    cx,
                    id,
                    SendErrorCode::ProviderRejected,
                    self.deps.clock.now(),
                    Some(&hold),
                )
                .await?
            }
            Err(MailSendError::RateLimited { .. }) => {
                self.finish_failed(
                    cx,
                    id,
                    SendErrorCode::RateLimited,
                    self.deps.clock.now(),
                    Some(&hold),
                )
                .await?
            }
            Err(MailSendError::Transient) => {
                self.finish_failed(
                    cx,
                    id,
                    SendErrorCode::Transient,
                    self.deps.clock.now(),
                    Some(&hold),
                )
                .await?
            }
            // A lost answer, an unexpected failure or a receipt under the key for another
            // message: the mail may have gone out, so it is never retried.
            Err(_) => {
                self.finish_failed(
                    cx,
                    id,
                    SendErrorCode::UnknownOutcome,
                    self.deps.clock.now(),
                    Some(&hold),
                )
                .await?
            }
        };
        hold.release().await?;
        Ok(SendOutcome {
            request: dto(&row)?,
            replayed: false,
        })
    }
}
