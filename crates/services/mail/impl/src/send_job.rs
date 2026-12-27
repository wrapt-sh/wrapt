//! Mail's queue registration and the queued delivery adapter.

use futures_core::future::BoxFuture;
use serde::Deserialize;
use std::sync::Arc;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, QueueSpec};
use wrapt_mail_api::EmailId;

use crate::{
    MailCore, QUEUE, SendTiming,
    attempt::{self, AttemptOutcome},
};

struct SendJob {
    core: MailCore,
    timing: SendTiming,
}

#[derive(Deserialize)]
struct Args {
    message_id: EmailId,
}

fn message(code: &str, smtp_status: Option<&str>) -> String {
    smtp_status.map_or_else(|| code.to_owned(), |status| format!("{code} {status}"))
}

impl JobHandler for SendJob {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: Args = cx.args()?;
            self.core.refresh_if_stale().await;
            match attempt::run(&self.core, cx.cx(), args.message_id, self.timing)
                .await
                .map_err(|_| JobError::retryable("database"))?
            {
                AttemptOutcome::Sent { .. }
                | AttemptOutcome::AlreadySent { .. }
                | AttemptOutcome::Missing => Ok(()),
                AttemptOutcome::InFlight { retry_after } => Err(JobError::snooze(retry_after)),
                AttemptOutcome::Transient { code, smtp_status } => {
                    Err(JobError::retryable(message(code, smtp_status.as_deref())))
                }
                AttemptOutcome::Failed { code, smtp_status } => Err(JobError::permanent(
                    "permanent",
                    message(code, smtp_status.as_deref()),
                )),
            }
        })
    }
}

/// Outbound delivery queue with four concurrent sends across the cluster.
#[must_use]
pub const fn queue_spec() -> QueueSpec {
    QueueSpec::new(QUEUE, 4)
}

/// The queued-send kind with timing from the mail configuration.
#[must_use]
pub fn send_job(core: MailCore) -> (JobSpec, Arc<dyn JobHandler>) {
    let timing = SendTiming::from_config(core.snapshot().config());
    send_job_with(core, timing)
}

/// The queued-send kind with explicit timing, primarily for real-worker cancellation tests.
#[must_use]
pub fn send_job_with(core: MailCore, timing: SendTiming) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: "mail.send",
            queue: QUEUE,
            max_attempts: 12,
            timeout: timing.job_timeout,
            critical: false,
        },
        Arc::new(SendJob { core, timing }),
    )
}
