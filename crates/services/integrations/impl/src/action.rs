//! The execute-and-persist boundary for outbound actions (ML1a task 6, ADR-0015 outbound layer,
//! ADR-0110 §3 and §11 M5).
//!
//! [`Integrations::persisting_mail`] wraps a raw [`GoogleMail`] (the connector's send). Around the
//! provider call it:
//!
//! 1. authorizes first: only a person's own session (not an agent, token or service) for their
//!    own `user_id`, before any stored result is looked at;
//! 2. finds the person's Google connection and namespaces the caller's key as
//!    `<connection id>:<key>` (review answer M3);
//! 3. answers a repeated key from `integrations.action_receipt` without a second provider call,
//!    or `IdempotencyKeyReused` when the message differs (a SHA-256 request fingerprint);
//! 4. after the provider accepted, writes the receipt and `integrations.action.executed` in one
//!    transaction; when that fails the message is out but unrecorded, so the answer is
//!    `OutcomeUnknown`, never a retryable failure;
//! 5. after a provider failure, writes `integrations.action.failed` (no receipt: the key stays
//!    free for a certain failure).
//!
//! The events carry the source's visibility (review answer B1): restricted to the sender and the
//! source's readers, with the source's data classes. Receipts hold ids only.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::FromRow;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::actor::Actor;
use wrapt_core::principal::PrincipalKind;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_events::AclSnapshot;
use wrapt_integrations_api::IntegrationsError;
use wrapt_integrations_api::domain::{ActionReceipts, GoogleMail};
use wrapt_integrations_api::dto::ConnectionId;
use wrapt_integrations_api::events::{
    ACTION_EXECUTED, ACTION_FAILED, ActionExecutedV1, ActionFailedV1, ActionReceiptRef,
};
use wrapt_integrations_api::mail::{
    ActionReceiptRecord, KIND_EMAIL, MailSendError, OutboundEmail, receipt_key,
};
use wrapt_integrations_api::sdk::{ActionReceipt, ConnSelector};

use crate::SCHEMA;
use crate::error::CoreResult;
use crate::events::{derive_uuid, emit, external_ref};
use crate::service::Integrations;
use wrapt_events::Subject;

const PROVIDER: &str = "google";

#[derive(FromRow)]
struct ReceiptRow {
    id: Uuid,
    connection_id: Uuid,
    kind: String,
    provider: String,
    idempotency_key: String,
    request_fingerprint: String,
    external_id: Option<String>,
    thread_id: Option<String>,
    status: String,
    created_at: Timestamp,
}

const SELECT_RECEIPT: &str = "SELECT id, connection_id, kind, provider, idempotency_key, \
     request_fingerprint, external_id, thread_id, status, created_at \
     FROM integrations.action_receipt WHERE idempotency_key = $1";

impl ReceiptRow {
    fn receipt(&self) -> ActionReceipt {
        ActionReceipt {
            external_id: self.external_id.clone(),
            detail: json!({"thread_id": self.thread_id}),
        }
    }

    fn record(self) -> ActionReceiptRecord {
        ActionReceiptRecord {
            id: self.id,
            connection_id: ConnectionId::from_uuid(self.connection_id),
            kind: self.kind,
            provider: self.provider,
            idempotency_key: self.idempotency_key,
            external_id: self.external_id,
            thread_id: self.thread_id,
            status: self.status,
            created_at: self.created_at,
        }
    }
}

/// The SHA-256 of what makes a message "the same" under a key, salted with the connection.
fn fingerprint(connection: ConnectionId, email: &OutboundEmail) -> String {
    use std::fmt::Write as _;
    let canonical = json!([
        connection.as_uuid(),
        email.to,
        email.cc,
        email.subject,
        email.body_md
    ]);
    let digest = Sha256::digest(canonical.to_string().as_bytes());
    digest.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

fn acl_of(sender: Uuid, email: &OutboundEmail) -> AclSnapshot {
    let mut principals = vec![sender];
    for reader in &email.context.readers {
        if !principals.contains(reader) {
            principals.push(*reader);
        }
    }
    AclSnapshot::restricted(principals).with_classes(email.context.data_classes)
}

/// The wrapper [`Integrations::persisting_mail`] returns.
struct PersistingMail {
    svc: Integrations,
    inner: Arc<dyn GoogleMail>,
}

impl Integrations {
    /// `inner` (the connector's raw send) behind the execute-and-persist boundary.
    #[must_use]
    pub fn persisting_mail(&self, inner: Arc<dyn GoogleMail>) -> Arc<dyn GoogleMail> {
        Arc::new(PersistingMail {
            svc: self.clone(),
            inner,
        })
    }

    async fn receipt_row(&self, key: &str) -> CoreResult<Option<ReceiptRow>> {
        let cx = self.system_cx();
        let mut tx = Tx::begin(&self.0.db, SCHEMA, &cx).await?;
        let row = sqlx::query_as::<_, ReceiptRow>(SELECT_RECEIPT)
            .bind(key)
            .fetch_optional(&mut *tx)
            .await?;
        tx.rollback().await?;
        Ok(row)
    }

    #[allow(clippy::too_many_arguments)]
    async fn record_executed(
        &self,
        cx: &Ctx,
        connection: ConnectionId,
        stored_key: &str,
        fingerprint: &str,
        sender: Uuid,
        email: &OutboundEmail,
        receipt: &ActionReceipt,
    ) -> CoreResult<ReceiptRow> {
        let id = Uuid::now_v7();
        let thread = receipt
            .detail
            .get("thread_id")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        let mut tx = Tx::begin(&self.0.db, SCHEMA, cx).await?;
        let inserted = sqlx::query(
            "INSERT INTO integrations.action_receipt (id, connection_id, kind, provider, \
             idempotency_key, request_fingerprint, external_id, thread_id, status, created_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'executed', $9) \
             ON CONFLICT (idempotency_key) DO NOTHING",
        )
        .bind(id)
        .bind(connection.as_uuid())
        .bind(KIND_EMAIL)
        .bind(PROVIDER)
        .bind(stored_key)
        .bind(fingerprint)
        .bind(&receipt.external_id)
        .bind(&thread)
        .bind(self.0.clock.now())
        .execute(&mut *tx)
        .await?;
        if inserted.rows_affected() == 0 {
            // A concurrent call recorded this key first: keep its receipt, write no second event.
            let existing = sqlx::query_as::<_, ReceiptRow>(SELECT_RECEIPT)
                .bind(stored_key)
                .fetch_one(&mut *tx)
                .await?;
            tx.rollback().await?;
            return Ok(existing);
        }
        emit(
            &self.0.events,
            &mut tx,
            ACTION_EXECUTED,
            Subject {
                reference: external_ref("integrations", &format!("action:{id}"))?,
                id,
                version: None,
            },
            &ActionExecutedV1 {
                kind: KIND_EMAIL.to_owned(),
                provider: PROVIDER.to_owned(),
                receipt: ActionReceiptRef {
                    id,
                    external_id: receipt.external_id.clone(),
                    thread_id: thread.clone(),
                },
                proposal_ref: email.context.proposal_ref.clone(),
                source_ref: email.context.source_ref.clone(),
                to: email.to.clone(),
                cc: email.cc.clone(),
                subject: email.subject.clone(),
                subject_refs: email.context.subject_refs.clone(),
            },
            acl_of(sender, email),
        )
        .await?;
        let row = sqlx::query_as::<_, ReceiptRow>(SELECT_RECEIPT)
            .bind(stored_key)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(row)
    }

    async fn record_failed(
        &self,
        cx: &Ctx,
        stored_key: &str,
        sender: Uuid,
        email: &OutboundEmail,
        error: &MailSendError,
    ) -> CoreResult<()> {
        let mut tx = Tx::begin(&self.0.db, SCHEMA, cx).await?;
        let digest = derive_uuid(stored_key);
        emit(
            &self.0.events,
            &mut tx,
            ACTION_FAILED,
            Subject {
                reference: external_ref("integrations", &format!("action_attempt:{digest}"))?,
                id: digest,
                version: None,
            },
            &ActionFailedV1 {
                kind: KIND_EMAIL.to_owned(),
                provider: PROVIDER.to_owned(),
                error_code: error.code().to_owned(),
                proposal_ref: email.context.proposal_ref.clone(),
                source_ref: email.context.source_ref.clone(),
                to: email.to.clone(),
                cc: email.cc.clone(),
                subject: email.subject.clone(),
                subject_refs: email.context.subject_refs.clone(),
            },
            acl_of(sender, email),
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

/// Failures worth an `integrations.action.failed` event: the provider side of a send. Refusals
/// before the provider (authorization, validation, a reused key) and our own faults are not.
const fn is_recorded(error: &MailSendError) -> bool {
    !matches!(
        error,
        MailSendError::Forbidden
            | MailSendError::Invalid(_)
            | MailSendError::IdempotencyKeyReused
            | MailSendError::Internal
    )
}

#[async_trait]
impl GoogleMail for PersistingMail {
    async fn send(
        &self,
        cx: &Ctx,
        user_id: Uuid,
        email: OutboundEmail,
        idempotency_key: &str,
    ) -> Result<ActionReceipt, MailSendError> {
        let principal = cx.principal();
        if principal.kind != PrincipalKind::Session
            || matches!(cx.actor(), Actor::Agent { .. })
            || principal.user_id.as_uuid() != user_id
        {
            return Err(MailSendError::Forbidden);
        }
        let internal = |error: &dyn std::fmt::Display| {
            tracing::warn!(%error, "integrations: the mail boundary failed");
            MailSendError::Internal
        };
        let row = self
            .svc
            .find_connection(PROVIDER, &ConnSelector::UserProvider(user_id))
            .await
            .map_err(|e| internal(&e))?;
        let Some(row) = row else {
            let error = MailSendError::NotEnabled;
            let key = format!("none:{user_id}:{idempotency_key}");
            if let Err(e) = self
                .svc
                .record_failed(cx, &key, user_id, &email, &error)
                .await
            {
                tracing::warn!(error = %e, "integrations: could not record the failed action");
            }
            return Err(error);
        };
        let connection = ConnectionId::from_uuid(row.id);
        let stored_key = receipt_key(connection, idempotency_key);
        let print = fingerprint(connection, &email);
        if let Some(existing) = self
            .svc
            .receipt_row(&stored_key)
            .await
            .map_err(|e| internal(&e))?
        {
            return if existing.request_fingerprint == print {
                Ok(existing.receipt())
            } else {
                Err(MailSendError::IdempotencyKeyReused)
            };
        }
        match self
            .inner
            .send(cx, user_id, email.clone(), &stored_key)
            .await
        {
            Ok(receipt) => {
                match self
                    .svc
                    .record_executed(
                        cx,
                        connection,
                        &stored_key,
                        &print,
                        user_id,
                        &email,
                        &receipt,
                    )
                    .await
                {
                    Ok(row) => Ok(row.receipt()),
                    Err(error) => {
                        // The provider accepted it; we cannot prove that. Never retryable.
                        tracing::error!(%error, "integrations: an accepted send was not recorded");
                        Err(MailSendError::OutcomeUnknown)
                    }
                }
            }
            Err(error) => {
                if is_recorded(&error)
                    && let Err(e) = self
                        .svc
                        .record_failed(cx, &stored_key, user_id, &email, &error)
                        .await
                {
                    tracing::warn!(error = %e, "integrations: could not record the failed action");
                }
                Err(error)
            }
        }
    }
}

#[async_trait]
impl ActionReceipts for Integrations {
    async fn action_receipt(
        &self,
        cx: &Ctx,
        idempotency_key: &str,
    ) -> Result<Option<ActionReceiptRecord>, IntegrationsError> {
        if !matches!(
            cx.principal().kind,
            PrincipalKind::System | PrincipalKind::ServiceAccount
        ) {
            return Err(IntegrationsError::Forbidden);
        }
        Ok(self
            .receipt_row(idempotency_key)
            .await?
            .map(ReceiptRow::record))
    }
}
