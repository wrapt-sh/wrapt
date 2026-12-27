//! One fenced delivery attempt. No transaction or cleanup guard spans the transport future.

use std::time::Duration;

use tracing::Instrument;
use wrapt_core::{Ctx, time::Timestamp};
use wrapt_db::Tx;
use wrapt_mail_api::{EmailError, EmailId, Mailbox, codes};

use crate::{
    MailConfig, MailCore, OutgoingEmail, SCHEMA, TransportError, TransportReceipt,
    repo::{self, MessageRow},
    service::system_ctx,
};

/// The limit includes attempts whose futures were dropped before recording their outcome.
pub const MAX_SEND_ATTEMPTS: u32 = 10;

/// Whole-transport budget, supervising job timeout and message lease.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SendTiming {
    /// Maximum time spent in the transport future.
    pub attempt_budget: Duration,
    /// Worker timeout, leaving room for database work.
    pub job_timeout: Duration,
    /// Message lease, outliving the worker's attempt.
    pub lease: Duration,
}

impl SendTiming {
    /// Network budget from SMTP settings; add 30 seconds for the job and 60 for the lease.
    #[must_use]
    pub fn from_config(config: &MailConfig) -> Self {
        let attempt_budget = config.attempt_budget();
        let job_timeout = attempt_budget + Duration::from_secs(30);
        Self {
            attempt_budget,
            job_timeout,
            lease: job_timeout + Duration::from_secs(60),
        }
    }
}

pub(crate) enum AttemptOutcome {
    Sent {
        provider_message_id: Option<String>,
    },
    AlreadySent {
        provider_message_id: Option<String>,
    },
    InFlight {
        retry_after: Duration,
    },
    Transient {
        code: &'static str,
        smtp_status: Option<String>,
    },
    Failed {
        code: &'static str,
        smtp_status: Option<String>,
    },
    Missing,
}

enum Claim {
    Ready(Box<MessageRow>),
    Done(AttemptOutcome),
}

pub(crate) fn after(now: Timestamp, duration: Duration) -> Result<Timestamp, EmailError> {
    jiff::SignedDuration::try_from(duration)
        .ok()
        .and_then(|d| now.as_jiff().checked_add(d).ok())
        .map(Timestamp::from_jiff)
        .ok_or(EmailError::Unavailable("clock"))
}

fn stored(row: Option<MessageRow>, now: Timestamp) -> Result<AttemptOutcome, EmailError> {
    let Some(row) = row else {
        return Ok(AttemptOutcome::Missing);
    };
    let code = repo::static_code(row.last_error_code.as_deref().unwrap_or("unknown"));
    match row.status.as_str() {
        "sent" => Ok(AttemptOutcome::AlreadySent {
            provider_message_id: row.provider_message_id,
        }),
        "failed" => Ok(AttemptOutcome::Failed {
            code,
            smtp_status: row.last_smtp_status,
        }),
        "sending" => {
            let lease = row.lease_until.ok_or(EmailError::Unavailable("database"))?;
            let retry_after = Duration::try_from(lease.as_jiff().duration_since(now.as_jiff()))
                .unwrap_or(Duration::ZERO);
            Ok(AttemptOutcome::InFlight { retry_after })
        }
        "pending" => Ok(AttemptOutcome::Transient {
            code,
            smtp_status: row.last_smtp_status,
        }),
        _ => Err(EmailError::Unavailable("database")),
    }
}

async fn claim(
    core: &MailCore,
    cx: &Ctx,
    id: EmailId,
    timing: SendTiming,
) -> Result<Claim, EmailError> {
    let now = core.0.clock.now();
    let until = after(now, timing.lease)?;
    let mut tx = Tx::begin(&core.0.db, SCHEMA, cx)
        .await
        .map_err(repo::database)?;
    loop {
        let row: Option<MessageRow> = sqlx::query_as(
            "UPDATE mail.message SET status = 'sending', attempts = attempts + 1, lease_until = $3, updated_at = $2 \
             WHERE id = $1 AND (status = 'pending' OR (status = 'sending' AND lease_until <= $2)) AND attempts < $4 RETURNING *")
            .bind(id.as_uuid()).bind(now).bind(until).bind(i64::from(MAX_SEND_ATTEMPTS))
            .fetch_optional(&mut *tx).await.map_err(repo::database)?;
        if let Some(row) = row {
            tx.commit().await.map_err(repo::database)?;
            return Ok(Claim::Ready(Box::new(row)));
        }
        let row = repo::get(&mut tx, id).await?;
        let claimable = row.as_ref().is_some_and(|row| {
            row.status == "pending"
                || (row.status == "sending" && row.lease_until.is_some_and(|lease| lease <= now))
        });
        if claimable {
            if row
                .as_ref()
                .is_some_and(|row| i64::from(row.attempts) >= i64::from(MAX_SEND_ATTEMPTS))
            {
                let exhausted: Option<MessageRow> = sqlx::query_as(
                    "UPDATE mail.message SET status = 'failed', last_error_code = $3, failed_at = $2, finished_at = $2, updated_at = $2, \
                     lease_until = NULL, subject = NULL, body_text = NULL, body_html = NULL \
                     WHERE id = $1 AND attempts >= $4 AND (status = 'pending' OR (status = 'sending' AND lease_until <= $2)) RETURNING *")
                    .bind(id.as_uuid()).bind(now).bind(codes::ATTEMPTS_EXHAUSTED).bind(i64::from(MAX_SEND_ATTEMPTS))
                    .fetch_optional(&mut *tx).await.map_err(repo::database)?;
                if let Some(row) = exhausted {
                    let outcome = stored(Some(row), now)?;
                    tx.commit().await.map_err(repo::database)?;
                    return Ok(Claim::Done(outcome));
                }
            }
            // A concurrent attempt may have returned to pending between UPDATE and SELECT.
            // Repeat the conditional claim; a raced exhaustion update is fenced as well.
            continue;
        }
        let outcome = stored(row, now)?;
        tx.commit().await.map_err(repo::database)?;
        return Ok(Claim::Done(outcome));
    }
}

async fn deliver(
    core: &MailCore,
    row: &MessageRow,
    budget: Duration,
) -> Result<TransportReceipt, TransportError> {
    let invalid = || TransportError::Permanent {
        code: codes::INVALID_MESSAGE,
        smtp_status: None,
    };
    let state = core.snapshot();
    let Some(transport) = state.transport() else {
        return Err(TransportError::Permanent {
            code: codes::MAIL_DISABLED,
            smtp_status: None,
        });
    };
    let email = OutgoingEmail {
        id: EmailId::from_uuid(row.id),
        from: state.from().cloned().ok_or_else(invalid)?,
        to: Mailbox::new(&row.recipient, row.recipient_name.as_deref()).map_err(|_| invalid())?,
        subject: row.subject.clone().ok_or_else(invalid)?,
        text: row.body_text.clone().ok_or_else(invalid)?,
        html: row.body_html.clone(),
    };
    tokio::time::timeout(budget, transport.send(&email))
        .await
        .unwrap_or(Err(TransportError::Transient {
            code: codes::TIMEOUT,
            smtp_status: None,
        }))
}

async fn record(
    core: &MailCore,
    cx: &Ctx,
    row: &MessageRow,
    result: Result<TransportReceipt, TransportError>,
) -> Result<AttemptOutcome, EmailError> {
    let (status, provider, error, smtp) = match result {
        Ok(receipt) => ("sent", receipt.provider_message_id, None, None),
        Err(error) => {
            let smtp = error.smtp_status().map(ToString::to_string);
            if error.is_transient() && i64::from(row.attempts) < i64::from(MAX_SEND_ATTEMPTS) {
                ("pending", None, Some(repo::static_code(error.code())), smtp)
            } else {
                let code = if error.is_transient() {
                    codes::ATTEMPTS_EXHAUSTED
                } else {
                    repo::static_code(error.code())
                };
                ("failed", None, Some(code), smtp)
            }
        }
    };
    let now = core.0.clock.now();
    let mut tx = Tx::begin(&core.0.db, SCHEMA, cx)
        .await
        .map_err(repo::database)?;
    // Successful delivery clears prior transient error metadata. Final records clear content.
    let changed = sqlx::query(
        "UPDATE mail.message SET status = $3, updated_at = $4, lease_until = NULL, \
         sent_at = CASE WHEN $3 = 'sent' THEN $4 ELSE sent_at END, failed_at = CASE WHEN $3 = 'failed' THEN $4 ELSE failed_at END, \
         finished_at = CASE WHEN $3 IN ('sent', 'failed') THEN $4 END, provider_message_id = $5, last_error_code = $6, last_smtp_status = $7, \
         subject = CASE WHEN $3 = 'pending' THEN subject END, body_text = CASE WHEN $3 = 'pending' THEN body_text END, body_html = CASE WHEN $3 = 'pending' THEN body_html END \
         WHERE id = $1 AND status = 'sending' AND attempts = $2")
        .bind(row.id).bind(row.attempts).bind(status).bind(now).bind(&provider).bind(error).bind(&smtp)
        .execute(&mut *tx).await.map_err(repo::database)?.rows_affected();
    let outcome = if changed == 0 {
        stored(repo::get(&mut tx, EmailId::from_uuid(row.id)).await?, now)?
    } else {
        match status {
            "sent" => AttemptOutcome::Sent {
                provider_message_id: provider,
            },
            "pending" => AttemptOutcome::Transient {
                code: error.unwrap_or("unknown"),
                smtp_status: smtp,
            },
            _ => AttemptOutcome::Failed {
                code: error.unwrap_or("unknown"),
                smtp_status: smtp,
            },
        }
    };
    tx.commit().await.map_err(repo::database)?;
    Ok(outcome)
}

pub(crate) async fn run(
    core: &MailCore,
    cx: &Ctx,
    id: EmailId,
    timing: SendTiming,
) -> Result<AttemptOutcome, EmailError> {
    let span = tracing::info_span!("mail.attempt", message_id = %id, template = tracing::field::Empty, delivery = tracing::field::Empty, attempt = tracing::field::Empty, outcome = tracing::field::Empty, error_code = tracing::field::Empty, smtp_status = tracing::field::Empty);
    async {
        let system = system_ctx(core.0.clock.clone(), cx);
        let outcome = match claim(core, &system, id, timing).await? {
            Claim::Done(outcome) => outcome,
            Claim::Ready(row) => {
                let span = tracing::Span::current();
                span.record("template", &row.template);
                span.record("delivery", &row.delivery);
                span.record("attempt", row.attempts);
                let result = deliver(core, &row, timing.attempt_budget).await;
                record(core, &system, &row, result).await?
            }
        };
        let (name, code, smtp) = match &outcome {
            AttemptOutcome::Sent { .. } => ("sent", None, None),
            AttemptOutcome::AlreadySent { .. } => ("already_sent", None, None),
            AttemptOutcome::Missing => ("missing", None, None),
            AttemptOutcome::InFlight { .. } => ("in_flight", None, None),
            AttemptOutcome::Transient { code, smtp_status } => {
                ("transient", Some(*code), smtp_status.as_deref())
            }
            AttemptOutcome::Failed { code, smtp_status } => {
                ("failed", Some(*code), smtp_status.as_deref())
            }
        };
        let span = tracing::Span::current();
        span.record("outcome", name);
        span.record("error_code", code);
        span.record("smtp_status", smtp);
        tracing::info!("mail attempt finished");
        Ok(outcome)
    }
    .instrument(span)
    .await
}
