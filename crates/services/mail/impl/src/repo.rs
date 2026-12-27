//! Bound queries against the mail schema; no database error text escapes this crate.

use sha2::{Digest, Sha256};
use uuid::Uuid;
use wrapt_core::{Ctx, time::Timestamp};
use wrapt_db::Tx;
use wrapt_mail_api::{
    Delivery, EmailError, EmailId, EmailMessage, EmailReceipt, EmailStatus, EmailView, codes,
};

pub(crate) fn database<T>(_: T) -> EmailError {
    EmailError::Unavailable("database")
}

pub(crate) fn static_code(value: &str) -> &'static str {
    codes::ALL
        .iter()
        .copied()
        .find(|&code| code == value)
        .unwrap_or("unknown")
}

fn fingerprint(message: &EmailMessage) -> Vec<u8> {
    fn part(hash: &mut Sha256, value: &str) {
        hash.update(u64::try_from(value.len()).unwrap_or(u64::MAX).to_be_bytes());
        hash.update(value.as_bytes());
    }
    let mut hash = Sha256::new();
    part(&mut hash, &message.template);
    part(&mut hash, &message.to.address().to_lowercase());
    hash.update([u8::from(message.to.name().is_some())]);
    part(&mut hash, message.to.name().unwrap_or_default());
    part(&mut hash, &message.subject);
    part(&mut hash, &message.text);
    hash.update([u8::from(message.html.is_some())]);
    part(
        &mut hash,
        message
            .html
            .as_ref()
            .map_or("", wrapt_mail_api::Html::as_str),
    );
    hash.finalize().to_vec()
}

pub(crate) async fn store(
    tx: &mut Tx,
    cx: &Ctx,
    message: &EmailMessage,
    delivery: Delivery,
    now: Timestamp,
) -> Result<EmailReceipt, EmailError> {
    let fingerprint = fingerprint(message);
    let id = EmailId::new();
    let inserted: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO mail.message (id, idempotency_key, fingerprint, delivery, template, recipient, recipient_name, subject, body_text, body_html, status, attempts, requested_by_kind, requested_by_user_id, correlation_id, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, 'pending', 0, $11, $12, $13, $14, $14) \
         ON CONFLICT (idempotency_key) DO NOTHING RETURNING id")
        .bind(id.as_uuid()).bind(&message.idempotency_key).bind(&fingerprint).bind(delivery.as_str()).bind(&message.template)
        .bind(message.to.address()).bind(message.to.name()).bind(&message.subject).bind(&message.text).bind(message.html.as_ref().map(wrapt_mail_api::Html::as_str))
        .bind(cx.actor().kind().as_str()).bind(cx.actor().user_id().as_uuid()).bind(cx.correlation_id().as_uuid()).bind(now)
        .fetch_optional(&mut **tx).await.map_err(database)?;
    if inserted.is_some() {
        return Ok(EmailReceipt {
            id,
            status: EmailStatus::Pending,
            created: true,
        });
    }
    let existing: Option<(Uuid, Vec<u8>, String, String)> = sqlx::query_as(
        "SELECT id, fingerprint, delivery, status FROM mail.message WHERE idempotency_key = $1",
    )
    .bind(&message.idempotency_key)
    .fetch_optional(&mut **tx)
    .await
    .map_err(database)?;
    let (id, old_fingerprint, old_delivery, status) =
        existing.ok_or(EmailError::Unavailable("database"))?;
    if old_fingerprint != fingerprint || old_delivery != delivery.as_str() {
        return Err(EmailError::IdempotencyKeyReused);
    }
    Ok(EmailReceipt {
        id: EmailId::from_uuid(id),
        status: EmailStatus::parse(&status).ok_or(EmailError::Unavailable("database"))?,
        created: false,
    })
}

#[derive(sqlx::FromRow)]
pub(crate) struct MessageRow {
    pub(crate) id: Uuid,
    pub(crate) template: String,
    pub(crate) delivery: String,
    pub(crate) status: String,
    pub(crate) attempts: i32,
    pub(crate) recipient: String,
    pub(crate) recipient_name: Option<String>,
    pub(crate) subject: Option<String>,
    pub(crate) body_text: Option<String>,
    pub(crate) body_html: Option<String>,
    pub(crate) lease_until: Option<Timestamp>,
    pub(crate) provider_message_id: Option<String>,
    pub(crate) last_error_code: Option<String>,
    pub(crate) last_smtp_status: Option<String>,
    pub(crate) created_at: Timestamp,
    pub(crate) sent_at: Option<Timestamp>,
    pub(crate) failed_at: Option<Timestamp>,
}

impl MessageRow {
    pub(crate) fn into_view(self) -> Result<EmailView, EmailError> {
        Ok(EmailView {
            id: EmailId::from_uuid(self.id),
            template: self.template,
            delivery: Delivery::parse(&self.delivery).ok_or(EmailError::Unavailable("database"))?,
            status: EmailStatus::parse(&self.status).ok_or(EmailError::Unavailable("database"))?,
            attempts: u32::try_from(self.attempts).map_err(database)?,
            provider_message_id: self.provider_message_id,
            error_code: self.last_error_code,
            smtp_status: self.last_smtp_status,
            created_at: self.created_at,
            sent_at: self.sent_at,
            failed_at: self.failed_at,
        })
    }
}

pub(crate) async fn get(tx: &mut Tx, id: EmailId) -> Result<Option<MessageRow>, EmailError> {
    sqlx::query_as("SELECT * FROM mail.message WHERE id = $1")
        .bind(id.as_uuid())
        .fetch_optional(&mut **tx)
        .await
        .map_err(database)
}
