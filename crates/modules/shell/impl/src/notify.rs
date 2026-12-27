//! The consumer `shell.notify` (plan D9): tells people's open screens what changed.
//!
//! * `inbox.item.*`: a kind-only `user:me` notice to the recipient (the client refetches);
//! * `review.proposal.*`: a kind-only `user:me` notice to each reviewer and the accountable
//!   user, deduplicated; test events send none;
//! * `comments.comment.*`: a notice of that kind on `activity:<subject>` (a
//!   [`BroadcastMessage::Activity`] with the commented entity's reference, id and ACL, so routing
//!   and authorization name the same entity, which the hub judges per connection). The comment
//!   change is committed before its event is published, so a refetch sees it.
//!
//! It does not use the in-memory notifier queue: it hands the messages to a [`Publisher`], by
//! default [`wrapt_realtime::broadcast::publish_now`], and returns only after the publisher
//! accepted them, so the consumer's cursor never moves past a notice that was not sent. A
//! failing publisher makes the handler retryable; a worker that stops before that replays the
//! event and sends the notice again (at least once).

use std::sync::Arc;

use async_trait::async_trait;
use futures_core::future::BoxFuture;
use wrapt_core::id::UserId;
use wrapt_db::Db;
use wrapt_events::{ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError};
use wrapt_realtime::broadcast::{BroadcastMessage, publish_now};
use wrapt_shell_api::events::{
    COMMENT_CLOSED, COMMENT_CREATED, COMMENT_DELETED, COMMENT_EDITED, COMMENT_REOPENED,
    INBOX_ITEM_CREATED, INBOX_ITEM_DONE, INBOX_ITEM_REOPENED, INBOX_ITEM_RESOLVED,
    INBOX_ITEM_SNOOZED, PROPOSAL_APPLIED, PROPOSAL_APPROVED, PROPOSAL_AUTO_APPLIED,
    PROPOSAL_EXPIRED, PROPOSAL_FAILED, PROPOSAL_REJECTED, PROPOSAL_REVERTED, PROPOSAL_SUBMITTED,
    PROPOSAL_WITHDRAWN, ProposalEventV1,
};

use crate::LateDeps;

/// The consumer's name.
pub const SHELL_NOTIFY: &str = "shell.notify";

/// The Inbox event types the consumer listens for.
const INBOX_TYPES: [&str; 5] = [
    INBOX_ITEM_CREATED,
    INBOX_ITEM_DONE,
    INBOX_ITEM_SNOOZED,
    INBOX_ITEM_RESOLVED,
    INBOX_ITEM_REOPENED,
];

/// The comment event types the consumer listens for.
const COMMENT_TYPES: [&str; 5] = [
    COMMENT_CREATED,
    COMMENT_EDITED,
    COMMENT_DELETED,
    COMMENT_CLOSED,
    COMMENT_REOPENED,
];

/// Every proposal transition, including submission.
const REVIEW_TYPES: [&str; 9] = [
    PROPOSAL_SUBMITTED,
    PROPOSAL_APPROVED,
    PROPOSAL_APPLIED,
    PROPOSAL_FAILED,
    PROPOSAL_REJECTED,
    PROPOSAL_EXPIRED,
    PROPOSAL_WITHDRAWN,
    PROPOSAL_AUTO_APPLIED,
    PROPOSAL_REVERTED,
];

/// A notice could not be sent.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the notice was not sent: {0}")]
pub struct PublishFailed(pub String);

/// Sends realtime notices and answers only once they are accepted.
#[async_trait]
pub trait Publisher: Send + Sync {
    /// Sends `messages`, in order.
    ///
    /// # Errors
    /// [`PublishFailed`] when they were not accepted; the caller retries.
    async fn publish(&self, db: &Db, messages: &[BroadcastMessage]) -> Result<(), PublishFailed>;
}

/// The default [`Publisher`]: `pg_notify` through [`publish_now`].
#[derive(Debug, Clone, Copy, Default)]
pub struct PgPublisher;

#[async_trait]
impl Publisher for PgPublisher {
    async fn publish(&self, db: &Db, messages: &[BroadcastMessage]) -> Result<(), PublishFailed> {
        publish_now(db, messages)
            .await
            .map_err(|e| PublishFailed(e.to_string()))
    }
}

/// The `shell.notify` consumer, publishing through Postgres.
#[must_use]
pub fn notify_consumer(late: LateDeps) -> ConsumerSpec {
    notify_consumer_with(late, Arc::new(PgPublisher))
}

/// The `shell.notify` consumer with an explicit [`Publisher`] (tests).
#[must_use]
pub fn notify_consumer_with(late: LateDeps, publisher: Arc<dyn Publisher>) -> ConsumerSpec {
    let types = INBOX_TYPES
        .into_iter()
        .chain(COMMENT_TYPES)
        .chain(REVIEW_TYPES)
        .collect();
    ConsumerSpec::new(
        SHELL_NOTIFY,
        EventFilter::Types(types),
        Arc::new(Notify { late, publisher }),
    )
}

struct Notify {
    late: LateDeps,
    publisher: Arc<dyn Publisher>,
}

fn user_notice(user_id: UserId, kind: &str) -> BroadcastMessage {
    BroadcastMessage::User {
        user_id,
        kind: kind.to_owned(),
        reference: None,
        id: None,
        acl: None,
        entity_id: None,
    }
}

/// The notices an event stands for, if any.
fn notices(event: &Event) -> Result<Vec<BroadcastMessage>, HandlerError> {
    let kind = event.event_type.as_str();
    if INBOX_TYPES.contains(&kind) {
        let recipient = event
            .payload
            .get("recipient_id")
            .and_then(serde_json::Value::as_str)
            .and_then(|s| s.parse::<UserId>().ok())
            .ok_or_else(|| HandlerError::permanent("the event has no recipient"))?;
        return Ok(vec![user_notice(recipient, kind)]);
    }
    if REVIEW_TYPES.contains(&kind) {
        if event
            .facets
            .as_ref()
            .and_then(|facets| facets.get("test"))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
        {
            return Ok(Vec::new());
        }
        let payload: ProposalEventV1 = serde_json::from_value(event.payload.clone())
            .map_err(|_| HandlerError::permanent("the proposal event has an invalid payload"))?;
        let mut recipients = payload.reviewers;
        recipients.push(payload.created_by);
        recipients.sort_unstable();
        recipients.dedup();
        return Ok(recipients
            .into_iter()
            .map(|recipient| user_notice(recipient, kind))
            .collect());
    }
    if COMMENT_TYPES.contains(&kind) {
        let id = event
            .payload
            .get("id")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| HandlerError::permanent("the event has no comment id"))?;
        return Ok(vec![BroadcastMessage::Activity {
            related_ids: Vec::new(),
            id: id.to_owned(),
            reference: event.subject.reference.to_string(),
            kind: event.event_type.clone(),
            notable: false,
            acl: event.acl.clone(),
            subject_id: event.subject.id,
        }]);
    }
    Ok(Vec::new())
}

impl EventHandler for Notify {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if self.late.get().is_none() {
                return Err(HandlerError::retryable("the shell is not wired yet"));
            }
            if !event.known {
                return Err(HandlerError::unsupported(
                    "the event type or version is unknown to this binary",
                ));
            }
            let messages = notices(event)?;
            if messages.is_empty() {
                return Ok(());
            }
            self.publisher
                .publish(cx.db(), &messages)
                .await
                .map_err(|e| HandlerError::retryable(e.to_string()))
        })
    }
}
