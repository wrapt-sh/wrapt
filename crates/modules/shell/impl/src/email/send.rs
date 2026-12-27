//! The send-and-record step both email jobs share (plan D8, §5.2): one call to
//! `EmailSender::send` per attempt, then its outcome recorded in a transaction of its own, so
//! no database transaction is open across the network call. Logs carry keys and codes, never
//! addresses or titles.

use std::time::Duration;

use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_jobs::{JobCtx, JobError};
use wrapt_mail_api::{EmailError, EmailMessage, codes};

use super::repo::{self, Finish};
use crate::ShellDeps;

/// The most mail key generations a delivery may use (`mail_generation` CHECK).
const MAX_GENERATION: i64 = 3;

/// The mail idempotency key for a generation: the delivery key itself for generation 0.
pub(crate) fn mail_key(key: &str, generation: i64) -> String {
    if generation == 0 {
        key.to_owned()
    } else {
        format!("{key}:g{generation}")
    }
}

/// What to do with the result of `send`.
#[derive(Debug, PartialEq, Eq)]
enum Next {
    /// Record this ending and finish the job.
    Record(Finish),
    /// Record this ending, then fail the attempt (the last attempt gave up).
    RecordThenRetry(Finish, &'static str),
    /// Move to the next mail key generation and retry.
    Bump,
    /// Retry with the job's backoff.
    Retry(&'static str),
    /// Run again after this long, without using the attempt.
    Snooze(Duration),
}

fn next(error: &EmailError, generation: i64, last_attempt: bool) -> Next {
    match error {
        EmailError::Transient { code } if last_attempt => {
            Next::RecordThenRetry(Finish::Failed("gave_up"), code)
        }
        EmailError::Transient { code } => Next::Retry(code),
        EmailError::InFlight { retry_after } => Next::Snooze(*retry_after),
        EmailError::Rejected { code } if *code == codes::ABANDONED => {
            if generation < MAX_GENERATION {
                Next::Bump
            } else {
                Next::Record(Finish::Failed("abandoned"))
            }
        }
        EmailError::Rejected { .. } => Next::Record(Finish::Failed("rejected")),
        EmailError::Invalid { .. } => Next::Record(Finish::Failed("invalid")),
        EmailError::Forbidden => {
            tracing::error!("mail refused the shell's system actor; this is a wiring bug");
            Next::Record(Finish::Failed("invalid"))
        }
        EmailError::Disabled => Next::Record(Finish::Skipped("mail_disabled")),
        EmailError::IdempotencyKeyReused => {
            tracing::error!("a delivery key was reused with other content; the template changed");
            Next::Record(Finish::Failed("content_changed"))
        }
        EmailError::Unavailable(_) | EmailError::NotFound => Next::Retry("unavailable"),
    }
}

/// Sends `message` as the system actor `component` (or records why it could not be built) and
/// records the outcome of the delivery `key`.
///
/// # Errors
/// A [`JobError`] for the outcomes the job must retry or snooze on.
pub(crate) async fn send_and_record(
    deps: &ShellDeps,
    cx: &JobCtx,
    component: &'static str,
    key: &str,
    generation: i64,
    message: Result<EmailMessage, EmailError>,
) -> Result<(), JobError> {
    let sender = Ctx::system(component, deps.clock.clone());
    let result = match message {
        Ok(message) => deps.mail.send(&sender, message).await,
        Err(error) => Err(error),
    };
    let last_attempt = cx.attempt() >= cx.max_attempts();
    match result {
        Ok(delivered) => {
            record(
                cx,
                key,
                &Finish::Sent {
                    email_id: delivered.id.as_uuid(),
                    provider_id: delivered.provider_message_id,
                },
            )
            .await
        }
        Err(error) => match next(&error, generation, last_attempt) {
            Next::Record(finish) => record(cx, key, &finish).await,
            Next::RecordThenRetry(finish, code) => {
                record(cx, key, &finish).await?;
                Err(JobError::retryable(format!("mail: {code}")))
            }
            Next::Bump => {
                bump(cx, key).await?;
                Err(JobError::retryable("mail abandoned the message; next key"))
            }
            Next::Retry(code) => {
                tracing::info!(key, code, "mail did not send; the job retries");
                Err(JobError::retryable(format!("mail: {code}")))
            }
            Next::Snooze(after) => Err(JobError::snooze(after)),
        },
    }
}

async fn record(cx: &JobCtx, key: &str, finish: &Finish) -> Result<(), JobError> {
    let mut tx = begin(cx).await?;
    repo::finish(&mut tx, key, finish, cx.cx().now())
        .await
        .map_err(storage)?;
    tx.commit().await.map_err(storage)
}

async fn bump(cx: &JobCtx, key: &str) -> Result<(), JobError> {
    let mut tx = begin(cx).await?;
    repo::bump_generation(&mut tx, key, cx.cx().now())
        .await
        .map_err(storage)?;
    tx.commit().await.map_err(storage)
}

async fn begin(cx: &JobCtx) -> Result<Tx, JobError> {
    Tx::begin(cx.db(), crate::SCHEMA, cx.cx())
        .await
        .map_err(storage)
}

fn storage(error: impl std::fmt::Display) -> JobError {
    tracing::error!(error = %error, "shell delivery storage failure");
    JobError::retryable("storage failure")
}
