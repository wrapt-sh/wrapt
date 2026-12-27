//! `meetings.meeting.held` from the calendar (plan G6 6, ADR-0046 "Meeting held", evidence 3):
//! every five minutes, a meeting whose scheduled end + 30 minutes has passed, that the calendar
//! has not cancelled, that an internal invitee accepted and that is not skipped, is held. Never
//! twice: a note later says `capture` through `meetings.meeting.updated`.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_graph::EntityMetaPatch;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};
use wrapt_meetings_api::HeldEvidence;
use wrapt_meetings_api::events::{HeldInvitee, MEETING_HELD, MeetingHeldV1};

use crate::SCHEMA;
use crate::deps::MeetingsDeps;
use crate::events::emit;
use crate::failure::Failure;
use crate::meeting;
use crate::settings::ensure_enabled;

/// The job kind.
pub const HELD_KIND: &str = "meetings.held";
/// How long after the scheduled end the calendar alone says a meeting took place.
const GRACE_MINUTES: i64 = 30;
/// How many meetings one run handles at most; the next run takes the rest.
const BATCH: i64 = 200;

struct Held(MeetingsDeps);

impl JobHandler for Held {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let cx = Ctx::system(HELD_KIND, self.0.clock.clone());
            if ensure_enabled(&self.0.settings, cx.principal()).is_err() {
                return Ok(());
            }
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = run(&self.0, &cx) => result.map_err(|e| e.job_error()),
            }
        })
    }
}

/// `meetings.held`: the calendar evidence for held, and the end of `scheduled` for meetings that
/// are over.
#[must_use]
pub fn held_job(deps: MeetingsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: HELD_KIND,
            queue: "maintenance",
            max_attempts: 3,
            timeout: Duration::from_secs(5 * 60),
            critical: false,
        },
        Arc::new(Held(deps)),
    )
}

/// Every five minutes, catching up once after a missed fire.
#[must_use]
pub fn held_schedule() -> StaticSchedule {
    StaticSchedule {
        name: HELD_KIND,
        cron: "*/5 * * * *",
        timezone: "UTC",
        kind: HELD_KIND,
        args: serde_json::json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}

async fn run(deps: &MeetingsDeps, cx: &Ctx) -> Result<(), Failure> {
    let now = cx.now();
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    crate::fence::ensure_open(&mut tx).await?;
    // A meeting that is over is no longer `scheduled`.
    let over: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE meetings.meeting SET status = 'awaiting_notes', version = version + 1, updated_at = $1, \
           crm_fact_version = crm_fact_version + 1 \
         WHERE status = 'scheduled' AND merged_into IS NULL AND scheduled_end <= $1 RETURNING id",
    )
    .bind(now)
    .fetch_all(&mut *tx)
    .await?;
    for id in over {
        deps.graph
            .update_entity(
                &mut tx,
                id,
                EntityMetaPatch {
                    title: None,
                    chip_state: Some(Some("awaiting_notes".to_owned())),
                    acl: None,
                },
            )
            .await?;
    }
    let due = Timestamp::from_jiff(now.as_jiff() - jiff::SignedDuration::from_mins(GRACE_MINUTES));
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT m.id FROM meetings.meeting m \
         WHERE m.merged_into IS NULL AND m.held_at IS NULL AND m.status <> 'cancelled' \
           AND m.record_decision <> 'skip' AND m.purged_at IS NULL \
           AND m.scheduled_end IS NOT NULL AND m.scheduled_end <= $1 \
           AND EXISTS (SELECT 1 FROM meetings.calendar_event_link l WHERE l.meeting_id = m.id) \
           AND EXISTS (SELECT 1 FROM meetings.participant p WHERE p.meeting_id = m.id \
                       AND p.internal AND NOT p.is_room AND p.response = 'accepted' \
                       AND p.role IN ('organiser', 'invitee')) \
         ORDER BY m.scheduled_end, m.id LIMIT $2",
    )
    .bind(due)
    .bind(BATCH)
    .fetch_all(&mut *tx)
    .await?;
    for id in ids {
        let row = meeting::load(&mut tx, id, true).await?;
        if row.held_at.is_some() {
            continue;
        }
        let held_at = row.scheduled_start.unwrap_or(now);
        sqlx::query("UPDATE meetings.meeting SET held_at = $2, held_evidence = 'calendar', crm_fact_version = crm_fact_version + 1 WHERE id = $1 AND held_at IS NULL")
            .bind(id)
            .bind(held_at)
            .execute(&mut *tx)
            .await?;
        let people: Vec<(String, Option<Uuid>, bool, String)> = sqlx::query_as(
            "SELECT email, user_id, internal, response FROM meetings.participant \
             WHERE meeting_id = $1 AND email IS NOT NULL AND NOT is_room \
               AND role IN ('organiser', 'invitee') ORDER BY email",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
        let facts = meeting::facts(&mut tx, id).await?;
        emit(
            deps,
            &mut tx,
            &facts,
            MEETING_HELD,
            &MeetingHeldV1 {
                meeting_id: id,
                meeting: facts.key(),
                evidence: HeldEvidence::Calendar,
                held_at,
                invitees: people
                    .into_iter()
                    .map(|(email, user_id, internal, response)| HeldInvitee {
                        email,
                        user_id,
                        internal,
                        accepted: response == "accepted",
                    })
                    .collect(),
                kind: facts.kind,
                category: facts.category.into(),
                visibility: facts.privacy,
                title: facts.event_title(),
            },
        )
        .await?;
    }
    tx.commit().await?;
    Ok(())
}
