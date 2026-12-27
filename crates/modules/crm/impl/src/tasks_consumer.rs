//! The `crm.tasks` consumer (CC4 D8): keeps `crm.linked_task` and the deals' next-action mirror
//! in step with Tasks. `*.updated` events carry only `changes`, so the consumer never rebuilds a
//! task from deltas: for every event it reads the task's current snapshot through
//! `TasksService::get` as `Ctx::system("crm.tasks", …)` (a missing or deleted task closes its
//! row) and upserts only a newer version. It runs while `crm.enabled` is off, so a
//! cursor never skips tasks.

use std::sync::Arc;

use futures_core::future::BoxFuture;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_events::{ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError};
use wrapt_tasks_api::TasksError;

use crate::{LateCrm, SCHEMA, service::Service};

/// The consumer's name, as listed in the composition pins and `processed_event`.
pub const TASKS_CONSUMER: &str = "crm.tasks";

const TYPES: &[&str] = &[
    "tasks.task.created",
    "tasks.task.suggested",
    "tasks.task.updated",
    "tasks.task.status_changed",
    "tasks.task.assigned",
    "tasks.task.suggestion_accepted",
    "tasks.task.suggestion_dismissed",
    "tasks.task.archived",
    "tasks.task.unarchived",
    "tasks.task.deleted",
    "tasks.task.restored",
];

/// The `crm.tasks` consumer over the late-bound CRM handles.
#[must_use]
pub fn tasks_consumer(late: LateCrm) -> ConsumerSpec {
    ConsumerSpec::new(
        TASKS_CONSUMER,
        EventFilter::Types(TYPES.to_vec()),
        Arc::new(Tasks(late)),
    )
}

struct Tasks(LateCrm);

fn retryable<T>(_: T) -> HandlerError {
    HandlerError::retryable("the crm task projection is unavailable")
}

impl EventHandler for Tasks {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if !event.known {
                return Err(HandlerError::unsupported(
                    "the task event version is unknown",
                ));
            }
            let deps = self
                .0
                .deps()
                .ok_or_else(|| HandlerError::retryable("the crm is not wired yet"))?;
            // The authoritative state first, outside any CRM transaction.
            let system = Ctx::system(TASKS_CONSUMER, deps.clock.clone());
            // The composition holds this consumer while Tasks is not enabled (its cursor stays,
            // so no event is lost); this is only the race of a disable between the two checks.
            let tasks = deps.tasks.get().ok_or_else(|| {
                HandlerError::retryable("the tasks module is not enabled right now")
            })?;
            let snapshot = match tasks
                .get(&system, &event.subject.reference.to_string())
                .await
            {
                Ok(task) => Some(task),
                Err(TasksError::NotFound) => None,
                Err(_) => {
                    return Err(HandlerError::retryable(
                        "the task could not be read right now",
                    ));
                }
            };
            let service = Service::new(deps.clone());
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
            service
                .apply_task(&mut tx, cx.ctx(), event.subject.id, snapshot.as_ref())
                .await
                .map_err(retryable)?;
            tx.commit().await.map_err(retryable)?;
            Ok(())
        })
    }
}
