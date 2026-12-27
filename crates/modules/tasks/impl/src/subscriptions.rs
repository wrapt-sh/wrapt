//! Subscription bookkeeping from comments and mentions. The module gate deliberately does
//! not apply: advancing a cursor while disabled must never lose subscriptions (WK1a D15/D16).
use crate::{
    LateTasks, SCHEMA,
    repo::{self, Which},
    service::Failure,
};
use futures_core::future::BoxFuture;
use std::sync::Arc;
use wrapt_core::{id::UserId, principal::PrincipalKind};
use wrapt_db::Tx;
use wrapt_events::{ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError};
use wrapt_graph::events::{USER_MENTIONED, UserMentionedV1};
use wrapt_shell_api::events::{COMMENT_CREATED, CommentEventV1};
use wrapt_tasks_api::TasksError;

/// Reacts to comments and user mentions about Tasks, even while `tasks.enabled` is off.
#[must_use]
pub fn subscriptions_consumer(late: LateTasks) -> ConsumerSpec {
    ConsumerSpec::new(
        "tasks.subscriptions",
        EventFilter::Types(vec![COMMENT_CREATED, USER_MENTIONED]),
        Arc::new(Subscriptions(late)),
    )
}
struct Subscriptions(LateTasks);
fn retryable<T>(_: T) -> HandlerError {
    HandlerError::retryable("the tasks subscription store is unavailable")
}
fn invalid<T>(_: T) -> HandlerError {
    HandlerError::permanent("the task subscription event payload is invalid")
}
impl EventHandler for Subscriptions {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if !event.known {
                return Err(HandlerError::unsupported(
                    "the subscription event version is unknown",
                ));
            }
            if !matches!(
                repo::parse_key(&event.subject.reference.to_string()),
                Some(Which::Number(_))
            ) {
                return Ok(());
            }
            let deps = self
                .0
                .get()
                .ok_or_else(|| HandlerError::retryable("tasks are not wired yet"))?;
            let (user, reason) = match event.event_type.as_str() {
                COMMENT_CREATED => {
                    let p: CommentEventV1 =
                        serde_json::from_value(event.payload.clone()).map_err(invalid)?;
                    (p.author_user_id, "commented")
                }
                USER_MENTIONED => {
                    let p: UserMentionedV1 =
                        serde_json::from_value(event.payload.clone()).map_err(invalid)?;
                    (UserId::from_uuid(p.user_id), "mentioned")
                }
                _ => {
                    return Err(HandlerError::unsupported(
                        "the subscription event type is unknown",
                    ));
                }
            };
            // The subscriber is resolved before the transaction opens (performance plan PF-15).
            let principal = deps
                .identity
                .principals_for(&[user], PrincipalKind::Session)
                .await
                .map_err(retryable)?
                .remove(&user)
                .flatten();
            let mut tx = Tx::begin(cx.db(), SCHEMA, cx.ctx())
                .await
                .map_err(retryable)?;
            if !crate::fence::dedupe(&mut tx, cx.consumer(), event.id)
                .await
                .map_err(retryable)?
            {
                tx.commit().await.map_err(retryable)?;
                return Ok(());
            }
            if let Some(principal) = principal {
                // Lock under the reader's Content predicate. Privacy writes lock the same row,
                // so a concurrent narrowing either removes this subscription or prevents it.
                match repo::read(
                    &mut tx,
                    &deps.graph,
                    &principal,
                    Which::Id(event.subject.id),
                    false,
                    true,
                )
                .await
                {
                    Ok(record) => repo::subscribe(
                        &mut tx,
                        record.row.id,
                        user.as_uuid(),
                        reason,
                        cx.ctx().now(),
                    )
                    .await
                    .map_err(retryable)?,
                    Err(Failure::Error(TasksError::NotFound)) => {}
                    Err(error) => return Err(retryable(error)),
                }
            }
            tx.commit().await.map_err(retryable)?;
            Ok(())
        })
    }
}
