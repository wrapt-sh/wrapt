//! The consumer `shell.email` (plan D4 "Scheduling"): for each `inbox.item.created` whose type
//! reaches the recipient's `email_immediate` channel it records a pending delivery and enqueues
//! the job `shell.deliver` for 15 minutes after the item was created. It runs as the system,
//! so the job never carries an agent's or a user's authority (ADR-0009, ADR-0007).

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::json;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_events::{
    ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError, dedupe,
};
use wrapt_jobs::JobDraft;
use wrapt_shell_api::events::INBOX_ITEM_CREATED;
use wrapt_shell_api::{Channel, ShellError};

use super::deliver::DELIVER_KIND;
use super::repo;
use crate::delivery::channels_in;
use crate::inbox::internal;
use crate::{LateDeps, ShellDeps};

/// The consumer's name (also its `shell.processed_event` key).
pub const EMAIL_CONSUMER: &str = "shell.email";

/// How long an item stays unseen before its immediate email is due (the owner's rule).
pub const IMMEDIATE_DELAY: Duration = Duration::from_secs(15 * 60);

/// The queue email jobs run on.
pub const MAIL_QUEUE: &str = "mail";

/// The channel name in the delivery key and the job's arguments.
pub(crate) const IMMEDIATE_CHANNEL: &str = "email_immediate";

/// The idempotency key of an item's immediate email (also the delivery key and the job's
/// `unique_key`).
pub(crate) fn immediate_key(item: Uuid) -> String {
    format!("shell.deliver:{item}:{IMMEDIATE_CHANNEL}")
}

/// The `shell.email` consumer.
#[must_use]
pub fn email_consumer(late: LateDeps) -> ConsumerSpec {
    ConsumerSpec::new(
        EMAIL_CONSUMER,
        EventFilter::Types(vec![INBOX_ITEM_CREATED]),
        Arc::new(Schedule { late }),
    )
}

struct Schedule {
    late: LateDeps,
}

impl EventHandler for Schedule {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            let Some(deps) = self.late.get() else {
                return Err(HandlerError::retryable("the shell is not wired yet"));
            };
            if !event.known {
                return Err(HandlerError::unsupported(
                    "the event type or version is unknown to this binary",
                ));
            }
            let item = event
                .payload
                .get("id")
                .and_then(serde_json::Value::as_str)
                .and_then(|s| s.parse::<Uuid>().ok())
                .ok_or_else(|| HandlerError::permanent("the event names no item"))?;
            schedule(deps, cx, event, item).await.map_err(|e| match e {
                ShellError::Unavailable(m) | ShellError::Internal(m) => HandlerError::retryable(m),
                other => HandlerError::permanent(other.to_string()),
            })
        })
    }
}

async fn schedule(
    deps: &ShellDeps,
    cx: &HandlerCtx,
    event: &Event,
    item: Uuid,
) -> Result<(), ShellError> {
    let mut tx = Tx::begin(&deps.db, crate::SCHEMA, cx.ctx())
        .await
        .map_err(internal)?;
    if !dedupe(&mut tx, EMAIL_CONSUMER, event.id)
        .await
        .map_err(internal)?
    {
        tx.commit().await.map_err(internal)?;
        return Ok(());
    }
    // The deadline comes from the item (the time the Inbox shows), not from the event's
    // database timestamp, so a lagging consumer never delays the email.
    let found: Option<(Timestamp, Uuid, String)> = sqlx::query_as(
        "SELECT created_at, recipient_id, type_id FROM shell.inbox_item WHERE id = $1",
    )
    .bind(item)
    .fetch_optional(&mut *tx)
    .await
    .map_err(internal)?;
    let Some((created_at, recipient, type_id)) = found else {
        tx.commit().await.map_err(internal)?;
        return Ok(());
    };
    let recipient = UserId::from_uuid(recipient);
    let channels = match channels_in(&mut tx, &deps.registry, recipient, &type_id).await {
        Ok(channels) => channels,
        Err(ShellError::UnknownType(_)) => {
            tracing::warn!("an item of a type this build does not know; no email");
            tx.commit().await.map_err(internal)?;
            return Ok(());
        }
        Err(other) => return Err(other),
    };
    if channels.contains(&Channel::EmailImmediate) {
        let key = immediate_key(item);
        let inserted = repo::insert_pending(
            &mut tx,
            recipient,
            IMMEDIATE_CHANNEL,
            &key,
            &[item],
            cx.ctx().now(),
        )
        .await
        .map_err(internal)?;
        if inserted {
            let jobs = deps.jobs.get().ok_or_else(|| {
                ShellError::Unavailable("the jobs handle is not bound".to_owned())
            })?;
            let due = Timestamp::from_jiff(
                created_at
                    .as_jiff()
                    .checked_add(IMMEDIATE_DELAY)
                    .map_err(internal)?,
            );
            let draft = JobDraft::new(
                DELIVER_KIND,
                &json!({"item_id": item.to_string(), "channel": IMMEDIATE_CHANNEL}),
            )
            .run_at(due)
            .unique_key(&key);
            jobs.enqueue(&mut tx, draft).await.map_err(internal)?;
        }
    }
    tx.commit().await.map_err(internal)?;
    Ok(())
}
