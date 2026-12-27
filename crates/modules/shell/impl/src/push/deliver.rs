//! Delivering a notification on the `push` channel (OS3f T4): the consumer `shell.push` fans an
//! `inbox.item.created` out into one job `shell.push` per (item, subscription) with a stable
//! unique key, and the job sends to that one device. A retry therefore reaches only the device
//! that failed, a replayed event (`dedupe`) enqueues nothing again, and each job ends in a
//! terminal outcome: sent, gone (the subscription is deleted), rejected or skipped.
//! [`WebPushChannel`] is the same send as a [`DeliveryChannel`], for callers that deliver
//! directly.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_core::future::BoxFuture;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_db::Tx;
use wrapt_events::{
    ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError, dedupe,
};
use wrapt_jobs::{JobCtx, JobDraft, JobError, JobHandler, JobSpec, QueueSpec};
use wrapt_shell_api::events::INBOX_ITEM_CREATED;
use wrapt_shell_api::{Channel, ShellError};

use super::keys::active_key;
use super::payload::{PayloadOutcome, payload_for};
use super::send::{PushSender, SendOutcome};
use super::store::{delete_by_id, get_subscription, list_subscriptions, record_success};
use crate::delivery::{Delivered, DeliveryChannel, DeliveryError, Notice, channels_in};
use crate::inbox::internal;
use crate::{LateDeps, SCHEMA, ShellDeps};

/// The consumer's name (also its `shell.processed_event` key).
pub const PUSH_CONSUMER: &str = "shell.push";
/// The job kind.
pub const PUSH_KIND: &str = "shell.push";
/// The queue push jobs run on.
pub const PUSH_QUEUE: &str = "push";

/// The `push` queue.
#[must_use]
pub const fn push_queue_spec() -> QueueSpec {
    QueueSpec::new(PUSH_QUEUE, 4)
}

/// The VAPID contact (RFC 8292 `sub`): the app's own https origin, else a reserved address.
fn subject(deps: &ShellDeps) -> String {
    if deps.app_origin.starts_with("https://") {
        deps.app_origin.trim_end_matches('/').to_owned()
    } else {
        "mailto:push@wrapt.invalid".to_owned()
    }
}

/// How one send ended, for the job or the channel to act on.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    /// Nothing more to do for this (item, subscription).
    Done,
    /// Run again after this long without using an attempt.
    Snooze(Duration),
    /// Try again with backoff.
    Retry(String),
}

/// Sends `item` to the subscription `sub_id` of `user`, after re-checking the current state.
async fn push_one(
    deps: &ShellDeps,
    sender: &PushSender,
    user: UserId,
    item: Uuid,
    sub_id: Uuid,
) -> Result<Step, ShellError> {
    let Some(sub) = get_subscription(deps, sub_id).await? else {
        return Ok(Step::Done); // gone: deleted since the fan-out
    };
    if sub.user_id != user.as_uuid() {
        return Ok(Step::Done);
    }
    // The push channel may have been switched off since the event.
    let cx = Ctx::system("shell.push", deps.clock.clone());
    let mut tx = Tx::begin(&deps.db, SCHEMA, &cx).await.map_err(internal)?;
    let item_type: Option<(String,)> =
        sqlx::query_as("SELECT type_id FROM shell.inbox_item WHERE id = $1")
            .bind(item)
            .fetch_optional(&mut *tx)
            .await
            .map_err(internal)?;
    let on = match item_type {
        None => false,
        Some((type_id,)) => match channels_in(&mut tx, &deps.registry, user, &type_id).await {
            Ok(channels) => channels.contains(&Channel::Push),
            Err(ShellError::UnknownType(_)) => false,
            Err(other) => return Err(other),
        },
    };
    tx.rollback().await.map_err(internal)?;
    if !on {
        return Ok(Step::Done);
    }
    let payload = match payload_for(deps, user, item).await? {
        PayloadOutcome::Ready(payload) => payload,
        PayloadOutcome::Skipped(_) => return Ok(Step::Done),
    };
    let key = active_key(deps).await?;
    if key.id != sub.vapid_key_id {
        return Ok(Step::Done); // bound to a retired key: rotation deletes it, never sent
    }
    let body = serde_json::to_vec(&payload).map_err(internal)?;
    let now = deps.clock.now().as_jiff().as_second();
    match sender.send(&key, &sub, &body, &subject(deps), now).await {
        SendOutcome::Delivered => {
            record_success(deps, sub.id).await?;
            Ok(Step::Done)
        }
        SendOutcome::Gone => {
            delete_by_id(deps, sub.id).await?;
            Ok(Step::Done)
        }
        SendOutcome::Snooze(after) => Ok(Step::Snooze(after)),
        SendOutcome::Transient(code) => Ok(Step::Retry(code)),
        SendOutcome::Rejected(status) => {
            tracing::warn!(
                status,
                "a push service rejected a subscription; not retried"
            );
            Ok(Step::Done)
        }
        SendOutcome::Refused(why) => {
            tracing::warn!(why, "a push destination was refused; not retried");
            Ok(Step::Done)
        }
    }
}

// ------------------------------------------------------------------------------------ channel

/// The `push` channel as a [`DeliveryChannel`]: sends each item to each of the person's
/// subscriptions, now.
pub struct WebPushChannel {
    deps: ShellDeps,
    sender: Arc<PushSender>,
}

impl std::fmt::Debug for WebPushChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebPushChannel").finish_non_exhaustive()
    }
}

impl WebPushChannel {
    /// A channel sending through `sender`.
    #[must_use]
    pub fn new(deps: ShellDeps, sender: Arc<PushSender>) -> Self {
        Self { deps, sender }
    }
}

#[async_trait]
impl DeliveryChannel for WebPushChannel {
    fn channel(&self) -> Channel {
        Channel::Push
    }

    async fn deliver(
        &self,
        _cx: &Ctx,
        user: UserId,
        items: &[Notice],
    ) -> Result<Delivered, DeliveryError> {
        let subs = list_subscriptions(&self.deps, user)
            .await
            .map_err(|e| DeliveryError::Transient(e.to_string()))?;
        let mut retry = None;
        for notice in items {
            for sub in &subs {
                match push_one(&self.deps, &self.sender, user, notice.item_id, sub.id).await {
                    Ok(Step::Done) => {}
                    Ok(Step::Snooze(_)) => retry = Some("the push service is busy".to_owned()),
                    Ok(Step::Retry(code)) => retry = Some(code),
                    Err(error) => return Err(DeliveryError::Transient(error.to_string())),
                }
            }
        }
        match retry {
            Some(why) => Err(DeliveryError::Transient(why)),
            None => Ok(Delivered { items: items.len() }),
        }
    }
}

// ------------------------------------------------------------------------------------ consumer

/// The `shell.push` consumer: one job per (item, subscription) for each new item whose type
/// reaches the recipient's `push` channel.
#[must_use]
pub fn push_consumer(late: LateDeps) -> ConsumerSpec {
    ConsumerSpec::new(
        PUSH_CONSUMER,
        EventFilter::Types(vec![INBOX_ITEM_CREATED]),
        Arc::new(FanOut { late }),
    )
}

struct FanOut {
    late: LateDeps,
}

fn job_key(item: Uuid, sub: Uuid) -> String {
    format!("shell.push:{item}:{sub}")
}

impl EventHandler for FanOut {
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
            fan_out(deps, cx, event, item).await.map_err(|e| match e {
                ShellError::Unavailable(m) | ShellError::Internal(m) => HandlerError::retryable(m),
                other => HandlerError::permanent(other.to_string()),
            })
        })
    }
}

async fn fan_out(
    deps: &ShellDeps,
    cx: &HandlerCtx,
    event: &Event,
    item: Uuid,
) -> Result<(), ShellError> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx.ctx())
        .await
        .map_err(internal)?;
    if !dedupe(&mut tx, PUSH_CONSUMER, event.id)
        .await
        .map_err(internal)?
    {
        tx.commit().await.map_err(internal)?;
        return Ok(());
    }
    let found: Option<(Uuid, String)> =
        sqlx::query_as("SELECT recipient_id, type_id FROM shell.inbox_item WHERE id = $1")
            .bind(item)
            .fetch_optional(&mut *tx)
            .await
            .map_err(internal)?;
    let Some((recipient, type_id)) = found else {
        tx.commit().await.map_err(internal)?;
        return Ok(());
    };
    let recipient = UserId::from_uuid(recipient);
    let channels = match channels_in(&mut tx, &deps.registry, recipient, &type_id).await {
        Ok(channels) => channels,
        Err(ShellError::UnknownType(_)) => {
            tracing::warn!("an item of a type this build does not know; no push");
            tx.commit().await.map_err(internal)?;
            return Ok(());
        }
        Err(other) => return Err(other),
    };
    if channels.contains(&Channel::Push) {
        let subs: Vec<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM shell.push_subscription WHERE user_id = $1 ORDER BY created_at, id",
        )
        .bind(recipient.as_uuid())
        .fetch_all(&mut *tx)
        .await
        .map_err(internal)?;
        if !subs.is_empty() {
            let jobs = deps.jobs.get().ok_or_else(|| {
                ShellError::Unavailable("the jobs handle is not bound".to_owned())
            })?;
            for (sub,) in subs {
                let draft = JobDraft::new(
                    PUSH_KIND,
                    &json!({"item_id": item.to_string(), "subscription_id": sub.to_string()}),
                )
                .unique_key(&job_key(item, sub));
                jobs.enqueue(&mut tx, draft).await.map_err(internal)?;
            }
        }
    }
    tx.commit().await.map_err(internal)?;
    Ok(())
}

// ----------------------------------------------------------------------------------------- job

/// The `shell.push` kind and its handler: sends one item to one subscription.
#[must_use]
pub fn push_job(late: LateDeps, sender: Arc<PushSender>) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: PUSH_KIND,
            queue: PUSH_QUEUE,
            max_attempts: 8,
            timeout: Duration::from_secs(60),
            critical: false,
        },
        Arc::new(Send { late, sender }),
    )
}

struct Send {
    late: LateDeps,
    sender: Arc<PushSender>,
}

#[derive(Deserialize)]
struct Args {
    item_id: Uuid,
    subscription_id: Uuid,
}

impl JobHandler for Send {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let Some(deps) = self.late.get() else {
                return Err(JobError::retryable("the shell is not wired yet"));
            };
            let args: Args = cx.args()?;
            // The recipient is the subscription's owner; a deleted subscription ends the job.
            let Some(sub) = get_subscription(deps, args.subscription_id)
                .await
                .map_err(shell_error)?
            else {
                return Ok(());
            };
            let user = UserId::from_uuid(sub.user_id);
            match push_one(deps, &self.sender, user, args.item_id, args.subscription_id)
                .await
                .map_err(shell_error)?
            {
                Step::Done => Ok(()),
                Step::Snooze(after) => Err(JobError::snooze(after)),
                Step::Retry(code) => Err(JobError::retryable(format!("push: {code}"))),
            }
        })
    }
}

fn shell_error(error: ShellError) -> JobError {
    match error {
        ShellError::Unavailable(m) | ShellError::Internal(m) => JobError::retryable(m),
        other => JobError::permanent("push", other.to_string()),
    }
}
