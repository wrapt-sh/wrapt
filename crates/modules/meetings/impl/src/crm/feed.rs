//! The `meetings.crm_feed` consumer (CC3 plan D6, MTG-FR-66): turns Meetings' own events into
//! the CRM's [`MeetingFact`]s.
//!
//! **One snapshot.** The consumer ignores what the triggering event says happened. It
//! reads the meeting in one statement (state, version, companies, title, times, summary line,
//! privacy, external participants) and derives the kind and the version from that row alone, so
//! the two can never come from different states: a backlogged `scheduled` event read after the
//! meeting was held sends `Held` with the version of that state; a delayed `updated` event can
//! never suppress a cancellation, because the snapshot says cancelled; a match that first
//! succeeds after the meeting was held sends `Held` with the new companies.
//!
//! **Kinds as built.** Cancelled, merged or deleted: `Cancelled`. Held with a summary:
//! `Summarized`. Held: `Held`. Otherwise `Scheduled`. `Updated` is never sent: the CRM treats
//! `Updated` like `Scheduled` except that it ignores a cancelled meeting, and Meetings can take a
//! cancellation back through an `updated` event only, so `Scheduled` is the one kind that states
//! "this meeting is live" at every time. The first `Held` or `Summarized` fact the CRM applies
//! runs its held handling (`held_applied`), which is why the first fact of a held meeting must be
//! one of those two kinds, and it is.
//!
//! Only meetings that have, or once had, companies are sent (`crm_fed`). The call to the CRM is
//! idempotent on the event id and ordered by version, so nothing is recorded here: a retry after
//! a failure simply sends the fact again. A private meeting carries no title, summary or
//! participants.

use std::sync::Arc;

use futures_core::future::BoxFuture;
use serde::Deserialize;
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_crm_api::{CrmError, MeetingFact, MeetingFactKind, Participant as CrmParticipant};
use wrapt_db::Tx;
use wrapt_events::{ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError};
use wrapt_meetings_api::events::{
    MEETING_ACL_CHANGED, MEETING_CANCELLED, MEETING_DELETED, MEETING_HELD, MEETING_RECORDED,
    MEETING_SCHEDULED, MEETING_SUMMARIZED, MEETING_UPDATED,
};

use crate::SCHEMA;
use crate::deps::LateMeetings;
use crate::meeting::effective_private;

/// The consumer name.
pub const CRM_FEED_CONSUMER: &str = "meetings.crm_feed";

/// The events that can change what the feed says. A deleted meeting is a `Cancelled` fact without
/// companies (the snapshot reads `deleted_at`).
pub const FEED_TRIGGERS: &[&str] = &[
    MEETING_SCHEDULED,
    MEETING_UPDATED,
    MEETING_ACL_CHANGED,
    MEETING_CANCELLED,
    MEETING_HELD,
    MEETING_SUMMARIZED,
    MEETING_RECORDED,
    MEETING_DELETED,
];

/// The longest summary line the CRM timeline gets.
const SUMMARY_LINE_MAX: usize = 200;

/// Sends the meeting's current fact to the CRM after each of Meetings' own events.
#[must_use]
pub fn crm_feed_consumer(late: LateMeetings) -> ConsumerSpec {
    ConsumerSpec::new(
        CRM_FEED_CONSUMER,
        EventFilter::Types(FEED_TRIGGERS.to_vec()),
        Arc::new(Feed(late)),
    )
}

struct Feed(LateMeetings);

/// The one row the fact is derived from.
#[derive(Debug)]
struct Snapshot {
    id: Uuid,
    number: i64,
    version: i64,
    fed: bool,
    cancelled: bool,
    held: bool,
    private: bool,
    title: String,
    starts: Option<Timestamp>,
    ends: Option<Timestamp>,
    summary: Option<String>,
    companies: Vec<String>,
    participants: Vec<(String, String)>,
}

#[derive(Deserialize)]
struct Person {
    email: String,
    name: String,
}

/// Reads the snapshot in a single statement: Postgres gives one statement one view of the data.
async fn snapshot(tx: &mut Tx, id: Uuid) -> Result<Option<Snapshot>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT m.id, m.number, m.status, m.held_at, m.merged_into, m.deleted_at, m.crm_fed, \
           m.crm_fact_version, m.title, m.scheduled_start, m.scheduled_end, m.actual_start, \
           m.actual_end, m.privacy, m.privacy_manual, m.record_decision, \
           (SELECT c.summary_md FROM meetings.capture c WHERE c.id = m.primary_capture_id) AS summary, \
           COALESCE((SELECT jsonb_agg(mc.company_ref ORDER BY mc.is_primary DESC, mc.company_ref) \
                     FROM meetings.meeting_company mc WHERE mc.meeting_id = m.id), '[]'::jsonb) AS companies, \
           COALESCE((SELECT jsonb_agg(jsonb_build_object('email', p.email, 'name', p.display_name) \
                                      ORDER BY p.email) \
                     FROM meetings.participant p \
                     WHERE p.meeting_id = m.id AND p.email IS NOT NULL AND NOT p.internal \
                       AND NOT p.is_room), '[]'::jsonb) AS participants \
         FROM meetings.meeting m WHERE m.id = $1",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(r) = row else { return Ok(None) };
    let status: String = r.try_get("status")?;
    let held_at: Option<Timestamp> = r.try_get("held_at")?;
    let merged: Option<Uuid> = r.try_get("merged_into")?;
    let deleted: Option<Timestamp> = r.try_get("deleted_at")?;
    let privacy: String = r.try_get("privacy")?;
    let manual: bool = r.try_get("privacy_manual")?;
    let decision: String = r.try_get("record_decision")?;
    let companies: Value = r.try_get("companies")?;
    let participants: Value = r.try_get("participants")?;
    let people: Vec<Person> = serde_json::from_value(participants).unwrap_or_default();
    Ok(Some(Snapshot {
        id: r.try_get("id")?,
        number: r.try_get("number")?,
        version: r.try_get("crm_fact_version")?,
        fed: r.try_get("crm_fed")?,
        cancelled: status == "cancelled" || merged.is_some() || deleted.is_some(),
        held: held_at.is_some() || status == "imported",
        private: effective_private(&privacy, manual, &decision),
        title: r.try_get("title")?,
        starts: r
            .try_get::<Option<Timestamp>, _>("actual_start")?
            .or(r.try_get::<Option<Timestamp>, _>("scheduled_start")?),
        ends: r
            .try_get::<Option<Timestamp>, _>("actual_end")?
            .or(r.try_get::<Option<Timestamp>, _>("scheduled_end")?),
        summary: r.try_get("summary")?,
        companies: serde_json::from_value(companies).unwrap_or_default(),
        participants: people.into_iter().map(|p| (p.email, p.name)).collect(),
    }))
}

/// The first line of a summary that is not a heading (a summary that is only headings gives the
/// first heading), at most 200 characters.
fn first_line(summary: &str) -> Option<String> {
    let lines = || summary.lines().map(str::trim).filter(|l| !l.is_empty());
    lines()
        .find(|l| !l.starts_with('#'))
        .or_else(|| lines().next())
        .map(|l| {
            l.trim_start_matches('#')
                .trim()
                .chars()
                .take(SUMMARY_LINE_MAX)
                .collect()
        })
}

/// The fact for `snapshot`, caused by `event`; `None` when the meeting never had companies.
fn fact_of(event: &Event, s: &Snapshot) -> Option<MeetingFact> {
    if !s.fed {
        return None;
    }
    let summary_line = s.summary.as_deref().and_then(first_line);
    let kind = if s.cancelled {
        MeetingFactKind::Cancelled
    } else if s.held {
        if summary_line.is_some() {
            MeetingFactKind::Summarized
        } else {
            MeetingFactKind::Held
        }
    } else {
        MeetingFactKind::Scheduled
    };
    let gone = kind == MeetingFactKind::Cancelled;
    Some(MeetingFact {
        event_id: event.id.as_uuid(),
        kind,
        meeting_ref: format!("M-{}", s.number),
        meeting_id: s.id,
        version: s.version,
        starts_at: s.starts,
        ended_at: s.ends,
        title: (!s.private).then(|| s.title.clone()),
        summary_first_line: if s.private { None } else { summary_line },
        participants: if s.private {
            Vec::new()
        } else {
            s.participants
                .iter()
                .map(|(email, name)| CrmParticipant {
                    email: email.clone(),
                    display_name: Some(name.clone()).filter(|n| !n.trim().is_empty()),
                })
                .collect()
        },
        private: s.private,
        company_refs: if gone {
            Vec::new()
        } else {
            s.companies.clone()
        },
    })
}

fn retryable<T: std::fmt::Display>(error: T) -> HandlerError {
    tracing::warn!(%error, "the CRM feed consumer failed");
    HandlerError::retryable("the meetings store or the CRM is unavailable")
}

impl EventHandler for Feed {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if !event.known || !FEED_TRIGGERS.contains(&event.event_type.as_str()) {
                return Err(HandlerError::unsupported(
                    "the event type or version is unknown",
                ));
            }
            let deps = self
                .0
                .get()
                .ok_or_else(|| HandlerError::retryable("meetings are not wired yet"))?;
            let mut tx = Tx::begin(cx.db(), SCHEMA, cx.ctx())
                .await
                .map_err(retryable)?;
            let snap = snapshot(&mut tx, event.subject.id)
                .await
                .map_err(retryable)?;
            // No statement writes: the CRM is called with no connection of ours held.
            tx.rollback().await.map_err(retryable)?;
            let Some(fact) = snap.as_ref().and_then(|s| fact_of(event, s)) else {
                return Ok(());
            };
            if !deps.availability.crm() {
                // The CRM is not enabled (PL5): the event is held, neither failed nor dropped;
                // the consumer gate normally defers it before this point.
                return Err(HandlerError::defer("the CRM is not enabled"));
            }
            let feed = deps
                .crm_feed()
                .ok_or_else(|| HandlerError::retryable("the CRM is not wired yet"))?;
            match feed.apply(cx.ctx(), fact).await {
                // Applied, duplicate, stale or a variant a later CRM adds: nothing more to do.
                Ok(_) => Ok(()),
                // The CRM kill switch is off: held, so the fact arrives when it is on again.
                Err(CrmError::Disabled) => Err(HandlerError::defer("the CRM is switched off")),
                Err(CrmError::Unavailable) => {
                    Err(HandlerError::retryable("the CRM is unavailable"))
                }
                Err(e) => {
                    tracing::warn!(error = %e, "the CRM refused a meeting fact");
                    Err(HandlerError::permanent("the CRM refused the meeting fact"))
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::first_line;

    #[test]
    fn first_line_skips_blank_lines_and_headings() {
        assert_eq!(
            first_line("\n\n## Pricing review\nMore").as_deref(),
            Some("More")
        );
        assert_eq!(
            first_line("## Pricing review").as_deref(),
            Some("Pricing review")
        );
        assert_eq!(first_line("  \n \n"), None);
        assert_eq!(first_line(&"x".repeat(500)).map(|l| l.len()), Some(200));
    }
}
