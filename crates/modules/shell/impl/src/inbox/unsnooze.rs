//! The job `inbox.unsnooze` (plan D8): brings snoozed items back when their time has come. An
//! event item reopens. A condition item first asks its [`ConditionCheck`], under the
//! recipient's own `Ctx`: still true reopens it, false resolves it (`condition_cleared`), and it
//! stays snoozed while nobody can say. Each item is changed in a transaction of its own by an
//! update guarded on the row as the job observed it (state, deadline and `updated_at`), so a
//! user's change or a newer snooze in between wins, and an `inbox.item.reopened` or `.resolved`
//! event is emitted with it.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::json;
use wrapt_core::actor::Actor;
use wrapt_core::id::UserId;
use wrapt_core::principal::PrincipalKind;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};
use wrapt_shell_api::events::{INBOX_ITEM_REOPENED, InboxItemReopenedV1};
use wrapt_shell_api::{ConditionItem, InboxItemId, Lifecycle, ShellError};

use super::model::{ItemRow, internal};
use super::repo;
use super::service::emit_resolved;
use crate::events::{ItemFacts, emit_item_event};
use crate::{LateDeps, ShellDeps};

/// The job kind and the schedule's name.
pub const KIND: &str = "inbox.unsnooze";
/// The queue the job runs on.
pub const QUEUE: &str = "maintenance";

const BATCH: i64 = 200;
const MAX_BATCHES: u32 = 50;

/// The `inbox.unsnooze` kind and its handler.
#[must_use]
pub fn unsnooze_job(late: LateDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: KIND,
            queue: QUEUE,
            max_attempts: 3,
            timeout: Duration::from_secs(5 * 60),
            critical: false,
        },
        Arc::new(Unsnooze { late }),
    )
}

/// Every minute; a missed fire runs once, a running job is not doubled.
#[must_use]
pub fn unsnooze_schedule() -> StaticSchedule {
    StaticSchedule {
        name: KIND,
        cron: "* * * * *",
        timezone: "UTC",
        kind: KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}

struct Unsnooze {
    late: LateDeps,
}

impl JobHandler for Unsnooze {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let Some(deps) = self.late.get() else {
                return Err(JobError::retryable("the shell is not wired yet"));
            };
            run(deps, cx).await.map_err(|e| match e {
                ShellError::Unavailable(m) | ShellError::Internal(m) => JobError::retryable(m),
                other => JobError::permanent("unsnooze", other.to_string()),
            })
        })
    }
}

async fn run(deps: &ShellDeps, cx: &JobCtx) -> Result<(), ShellError> {
    let now = cx.cx().now();
    // The last row of the previous batch: items kept snoozed stay behind it.
    let mut after: Option<(Timestamp, uuid::Uuid)> = None;
    let mut away = BTreeSet::new();
    for _ in 0..MAX_BATCHES {
        if cx.cancelled().is_cancelled() {
            return Err(ShellError::Unavailable("cancelled".to_owned()));
        }
        let mut tx = Tx::begin(cx.db(), crate::SCHEMA, cx.cx())
            .await
            .map_err(internal)?;
        let due = repo::due_snoozed(&mut tx, now, after, BATCH)
            .await
            .map_err(internal)?;
        tx.rollback().await.map_err(internal)?;
        if let Some(last) = due.last()
            && let Some(until) = last.snoozed_until
        {
            after = Some((until, last.id));
        }
        for item in &due {
            bring_back(deps, cx, item, now, &mut away).await?;
        }
        if i64::try_from(due.len()).unwrap_or(i64::MAX) < BATCH {
            break;
        }
    }
    Ok(())
}

/// What happens to a snoozed item whose time has come.
enum Verdict {
    Reopen,
    Resolve(&'static str),
    /// The item stays snoozed: its module is not enabled and the check is not run, or the check
    /// cannot say now.
    Keep,
}

/// The modules in `away` could not answer in this run: nobody asks them again, so they do not
/// hold up the items of others.
async fn verdict(
    deps: &ShellDeps,
    item: &ItemRow,
    away: &mut BTreeSet<String>,
) -> Result<Verdict, ShellError> {
    if item.lifecycle()? != Lifecycle::Condition || item.overflow {
        return Ok(Verdict::Reopen);
    }
    if deps.registry.condition_gated(&item.type_id) {
        return Ok(Verdict::Keep);
    }
    let Some(check) = deps.registry.condition(&item.type_id) else {
        return Ok(Verdict::Reopen);
    };
    let module = item.type_id.split('.').next().unwrap_or(&item.type_id);
    if away.contains(module) {
        return Ok(Verdict::Keep);
    }
    let user = UserId::from_uuid(item.recipient_id);
    let principal = deps
        .identity
        .principal_for(user, PrincipalKind::Session)
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "identity lookup failed");
            ShellError::Unavailable("identity".to_owned())
        })?;
    let Some(principal) = principal else {
        return Ok(Verdict::Resolve("recipient_inactive"));
    };
    let cx = Ctx::builder(
        Actor::User { user_id: user },
        principal,
        Arc::clone(&deps.clock),
    )
    .build()
    .map_err(internal)?;
    let condition = ConditionItem {
        type_id: item.type_id.clone(),
        subject_ref: item.subject_ref.as_deref().and_then(|r| r.parse().ok()),
        source_ref: item.source_ref.clone(),
        dedupe_key: item.dedupe_key.clone(),
    };
    Ok(match check.holds(&cx, &condition).await {
        Some(true) => Verdict::Reopen,
        Some(false) => Verdict::Resolve("condition_cleared"),
        None => {
            away.insert(module.to_owned());
            Verdict::Keep
        }
    })
}

async fn bring_back(
    deps: &ShellDeps,
    cx: &JobCtx,
    item: &ItemRow,
    now: Timestamp,
    away: &mut BTreeSet<String>,
) -> Result<(), ShellError> {
    let verdict = verdict(deps, item, away).await?;
    if matches!(verdict, Verdict::Keep) {
        return Ok(());
    }
    let mut tx = Tx::begin(cx.db(), crate::SCHEMA, cx.cx())
        .await
        .map_err(internal)?;
    match verdict {
        Verdict::Reopen => {
            if repo::reopen(&mut tx, item, now).await.map_err(internal)? {
                let class = item.class()?;
                let recipient = UserId::from_uuid(item.recipient_id);
                emit_item_event(
                    &deps.events,
                    &mut tx,
                    INBOX_ITEM_REOPENED,
                    &ItemFacts {
                        id: item.id,
                        recipient,
                        type_id: &item.type_id,
                        class,
                    },
                    &InboxItemReopenedV1 {
                        id: InboxItemId::from_uuid(item.id),
                        recipient_id: recipient,
                        type_id: item.type_id.clone(),
                        class,
                    },
                )
                .await
                .map_err(internal)?;
            }
        }
        Verdict::Keep => {}
        Verdict::Resolve(reason) => {
            if let Some(row) = repo::resolve_snoozed(&mut tx, item, reason, now)
                .await
                .map_err(internal)?
            {
                emit_resolved(deps, &mut tx, std::slice::from_ref(&row), reason).await?;
            }
        }
    }
    tx.commit().await.map_err(internal)?;
    Ok(())
}
