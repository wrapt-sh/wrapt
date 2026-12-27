//! The `campaigns.tasks` consumer (plan decision 1, amendment A9): keeps `campaigns.task_index`
//! in step with Tasks. Task events carry only deltas, so for every event the consumer reads the
//! task's current snapshot through `TasksService::get` as `Ctx::system("campaigns.tasks", …)`
//! (a missing task is gone), outside its own transaction, and upserts only a newer version. A
//! task is indexed while it is neither deleted nor archived and its `source.ref` is a campaign
//! key; the row is removed when the task loses that reference. It runs while `campaigns.enabled`
//! is off, so a cursor never skips tasks.

use std::sync::Arc;

use futures_core::future::BoxFuture;
use wrapt_campaigns_api::PREFIX;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_events::{
    ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError, dedupe,
};
use wrapt_tasks_api::{Task, TasksError};

use crate::service::{Failure, Service};
use crate::{LateCampaigns, SCHEMA, repo};

/// The consumer's name, as listed in the composition pins and `processed_event`.
pub const TASKS_CONSUMER: &str = "campaigns.tasks";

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

/// The `campaigns.tasks` consumer over the late-bound module handles.
#[must_use]
pub fn tasks_consumer(late: LateCampaigns) -> ConsumerSpec {
    ConsumerSpec::new(
        TASKS_CONSUMER,
        EventFilter::Types(TYPES.to_vec()),
        Arc::new(Tasks(late)),
    )
}

struct Tasks(LateCampaigns);

fn retryable<T>(_: T) -> HandlerError {
    HandlerError::retryable("the campaign task index is unavailable")
}

/// The number of the campaign a task names as its source, if any.
fn campaign_number(task: &Task) -> Option<i64> {
    let reference = &task.source.as_ref()?.reference;
    reference
        .strip_prefix(&format!("{}-", PREFIX.as_str()))?
        .parse::<i64>()
        .ok()
        .filter(|n| *n > 0)
}

/// Projects one task into the index: the snapshot is `None` for a task that no longer exists.
/// Returns the campaign when the task entered (or re-entered) the index under it.
pub(crate) async fn apply_task(
    tx: &mut Tx,
    task_id: uuid::Uuid,
    snapshot: Option<&Task>,
) -> Result<Option<uuid::Uuid>, Failure> {
    let live = snapshot.filter(|t| t.deleted_at.is_none() && t.archived_at.is_none());
    let campaign = match live.and_then(campaign_number) {
        Some(number) => repo::campaign_id_of_number(tx, number).await?,
        None => None,
    };
    let held = repo::indexed_task_version(tx, task_id).await?;
    let (Some(task), Some(campaign)) = (live, campaign) else {
        if held.is_some() {
            repo::remove_task_index(tx, task_id).await?;
        }
        return Ok(None);
    };
    if held.is_some_and(|v| v >= task.version.get()) {
        // Not newer than what the index holds: nothing to write.
        return Ok(None);
    }
    repo::upsert_task_index(tx, campaign, task).await?;
    Ok(held.is_none().then_some(campaign))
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
                .ok_or_else(|| HandlerError::retryable("campaigns is not wired yet"))?;
            // The authoritative state first, outside any Campaigns transaction.
            let system = Ctx::system(TASKS_CONSUMER, deps.clock.clone());
            // The composition holds this consumer while Tasks is not enabled (its cursor stays);
            // this is only the race of a disable between the two checks.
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
            let mut tx = Tx::begin(cx.db(), SCHEMA, cx.ctx())
                .await
                .map_err(retryable)?;
            // The purge fence: the event waits with its cursor kept (deferred, no attempt used).
            if crate::fence::is_set(&mut tx).await.map_err(retryable)? {
                tx.rollback().await.map_err(retryable)?;
                return Err(HandlerError::defer("the campaigns purge fence is set"));
            }
            if !dedupe(&mut tx, cx.consumer(), event.id)
                .await
                .map_err(retryable)?
            {
                tx.commit().await.map_err(retryable)?;
                return Ok(());
            }
            let entered = apply_task(&mut tx, event.subject.id, snapshot.as_ref())
                .await
                .map_err(retryable)?;
            // A task that enters the index under a restricted campaign takes the campaign's
            // access: Tasks does not know it, and the job that narrowed the others has run.
            if let (Some(campaign), Some(task)) = (entered, snapshot.as_ref()) {
                Service::new(deps.clone())
                    .enforce_acl_on_entry(&mut tx, campaign, task)
                    .await
                    .map_err(retryable)?;
            }
            tx.commit().await.map_err(retryable)?;
            Ok(())
        })
    }
}
