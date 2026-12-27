//! Consumers (plan D16, D20): `ab.tasks` follows deleted origin tasks, `ab.meetings` links
//! summarized meetings to the experiments they mention (ABT-FR-09), `ab.metrics` marks the
//! experiments that pin an older version of a metric the catalog just versioned.

use std::sync::Arc;

use futures_core::future::BoxFuture;
use wrapt_db::Tx;
use wrapt_events::{
    ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError, dedupe,
};

use crate::{LateAb, SCHEMA, service::Service};

/// The consumer of Tasks' deletions.
pub const TASKS_CONSUMER: &str = "ab.tasks";
/// The consumer of summarized meetings.
pub const MEETINGS_CONSUMER: &str = "ab.meetings";
/// The consumer of new metric versions.
pub const METRICS_CONSUMER: &str = "ab.metrics";

#[derive(Clone, Copy)]
enum Source {
    Tasks,
    Meetings,
    Metrics,
}

struct Handler {
    late: LateAb,
    source: Source,
}

/// `ab.tasks` on `tasks.task.deleted`.
#[must_use]
pub fn tasks_consumer(late: LateAb) -> ConsumerSpec {
    ConsumerSpec::new(
        TASKS_CONSUMER,
        EventFilter::Types(vec!["tasks.task.deleted"]),
        Arc::new(Handler {
            late,
            source: Source::Tasks,
        }),
    )
}

/// `ab.meetings` on `meetings.meeting.summarized`.
#[must_use]
pub fn meetings_consumer(late: LateAb) -> ConsumerSpec {
    ConsumerSpec::new(
        MEETINGS_CONSUMER,
        EventFilter::Types(vec!["meetings.meeting.summarized"]),
        Arc::new(Handler {
            late,
            source: Source::Meetings,
        }),
    )
}

/// `ab.metrics` on `analytics.metric.versioned`.
#[must_use]
pub fn metrics_consumer(late: LateAb) -> ConsumerSpec {
    ConsumerSpec::new(
        METRICS_CONSUMER,
        EventFilter::Types(vec!["analytics.metric.versioned"]),
        Arc::new(Handler {
            late,
            source: Source::Metrics,
        }),
    )
}

fn retryable<T>(_: T) -> HandlerError {
    HandlerError::retryable("the A/B tests store is unavailable")
}

impl EventHandler for Handler {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if !event.known {
                return Err(HandlerError::unsupported("the event version is unknown"));
            }
            let deps = self
                .late
                .deps()
                .ok_or_else(|| HandlerError::retryable("the A/B tests module is not wired yet"))?;
            let consumer = match self.source {
                Source::Tasks => TASKS_CONSUMER,
                Source::Meetings => MEETINGS_CONSUMER,
                Source::Metrics => METRICS_CONSUMER,
            };
            let service = Service::new(deps.clone());
            let mut tx = Tx::begin(cx.db(), SCHEMA, cx.ctx())
                .await
                .map_err(retryable)?;
            // A plugin purge in progress: nothing is applied and the event is not acknowledged;
            // the consumer keeps its cursor and resumes after an enable (PL7).
            if crate::fence::is_set(&mut tx).await.map_err(retryable)? {
                let _ = tx.rollback().await;
                return Err(HandlerError::defer("a plugin purge is running"));
            }
            if !dedupe(&mut tx, consumer, event.id)
                .await
                .map_err(retryable)?
            {
                tx.commit().await.map_err(retryable)?;
                return Ok(());
            }
            match self.source {
                Source::Tasks => {
                    service
                        .apply_task_deleted(&mut tx, cx.ctx(), event.subject.id)
                        .await
                }
                Source::Meetings => {
                    service
                        .apply_meeting_summarized(&mut tx, event.subject.id)
                        .await
                }
                Source::Metrics => {
                    service
                        .apply_metric_versioned(&mut tx, &event.payload)
                        .await
                }
            }
            .map_err(retryable)?;
            tx.commit().await.map_err(retryable)?;
            Ok(())
        })
    }
}
