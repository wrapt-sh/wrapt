//! The per-user copy of a calendar event (`meetings.calendar_event`, plan D2): written in feed
//! order by the consumer, so a snapshot marker sees exactly the events before it. A private or
//! minimised event keeps ids, times and visibility only; no description is stored, only whether
//! it carried an opt-out marker. An event whose meeting was erased for a privacy request (its link
//! is erasure-locked) keeps its title, organiser and attendees: later changes of the people are
//! ignored (CC3 D9).

use serde_json::Value;
use sqlx::FromRow;
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_db::Tx;
use wrapt_integrations_api::events::{
    GoogleCalendarEvent, GoogleCalendarEventSyncedV1, GoogleEventTime,
};

use super::conference;
use crate::failure::Failure;

/// One cached copy, as the resolver reads it.
#[derive(Debug, Clone, FromRow)]
pub(crate) struct CalRow {
    pub id: Uuid,
    pub owner_user_id: Uuid,
    pub event_id: String,
    pub ical_uid: Option<String>,
    pub recurring_event_id: Option<String>,
    pub original_start: Option<Timestamp>,
    pub status: String,
    pub visibility: Option<String>,
    pub minimized: bool,
    pub starts_at: Option<Timestamp>,
    pub ends_at: Option<Timestamp>,
    pub timezone: Option<String>,
    pub title: Option<String>,
    pub organiser_email: Option<String>,
    pub attendees: Value,
    pub conference_key: Option<String>,
    pub updated: Option<Timestamp>,
    pub connection_id: Option<Uuid>,
    pub is_master: bool,
    pub opt_out_marker: bool,
    pub multiple_links: bool,
    pub account_email: Option<String>,
    pub zoom_host: String,
}

impl CalRow {
    pub(crate) fn cancelled(&self) -> bool {
        self.status == "cancelled"
    }

    pub(crate) fn private(&self) -> bool {
        matches!(self.visibility.as_deref(), Some("private" | "confidential"))
    }
}

pub(crate) async fn load(
    tx: &mut Tx,
    owner: Uuid,
    event_id: &str,
) -> Result<Option<CalRow>, Failure> {
    Ok(sqlx::query_as(
        "SELECT * FROM meetings.calendar_event WHERE owner_user_id = $1 AND event_id = $2",
    )
    .bind(owner)
    .bind(event_id)
    .fetch_optional(&mut **tx)
    .await?)
}

fn instant(t: Option<&GoogleEventTime>) -> Option<Timestamp> {
    t.and_then(|t| t.date_time)
}

fn has_marker(event: &GoogleCalendarEvent, markers: &[String]) -> bool {
    let haystack = [event.summary.as_deref(), event.description.as_deref()]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("\n")
        .to_lowercase();
    markers.iter().any(|m| {
        let m = m.trim().to_lowercase();
        !m.is_empty() && haystack.contains(&m)
    })
}

/// The last day of an all-day event: Google's `end.date` is exclusive, so it is that date minus
/// one day; with no `end.date` it is `start.date`. `None` for a timed event, an unparsable date,
/// or an end that is not after the start (unknown: such a row is never expired by date).
pub(crate) fn last_day(event: &GoogleCalendarEvent) -> Option<jiff::civil::Date> {
    let start = event.start.as_ref()?;
    if start.date_time.is_some() {
        return None;
    }
    let first: jiff::civil::Date = start.date.as_deref()?.parse().ok()?;
    let Some(end) = event.end.as_ref() else {
        return Some(first);
    };
    if end.date_time.is_some() {
        return None;
    }
    let Some(end) = end.date.as_deref() else {
        return Some(first);
    };
    let end: jiff::civil::Date = end.parse().ok()?;
    if end <= first {
        return None;
    }
    end.checked_sub(jiff::Span::new().days(1)).ok()
}

/// What an upsert did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Upsert {
    /// The row was written (new or newer).
    Applied,
    /// A newer version is stored; the event changed nothing.
    Stale,
}

/// The version of an event for job keys: Google's `updated` in milliseconds.
pub(crate) fn version_of(event: &GoogleCalendarEvent) -> i64 {
    event.updated.map_or(0, |t| t.as_jiff().as_millisecond())
}

/// Stores one event of one user's calendar. `inherit_conference` is the key a series' master
/// carries, for an expanded instance that names none of its own. `expanded` marks rows Meetings
/// materialised itself (a snapshot marker does not cancel them).
pub(crate) async fn upsert(
    tx: &mut Tx,
    payload: &GoogleCalendarEventSyncedV1,
    markers: &[String],
    inherit_conference: Option<&str>,
    expanded: bool,
) -> Result<Upsert, Failure> {
    let e = &payload.event;
    let owner = payload.owner_user_id;
    let listing = payload.listing_id.map(|l| l.to_string());
    let account = payload.account_email.as_deref().map(str::to_lowercase);
    // A bare deletion marker changes the status and nothing else.
    if e.status == "cancelled" && e.start.is_none() && e.summary.is_none() && e.attendees.is_empty()
    {
        let updated = sqlx::query(
            "UPDATE meetings.calendar_event SET status = 'cancelled', \
               ends_on_of = CASE WHEN ends_on_of IS NOT DISTINCT FROM updated \
                                 THEN COALESCE($3, updated) ELSE ends_on_of END, \
               updated = COALESCE($3, updated), listing_id = COALESCE($4, listing_id), \
               expanded = expanded AND $5 \
             WHERE owner_user_id = $1 AND event_id = $2 \
               AND (updated IS NULL OR $3 IS NULL OR $3 >= updated)",
        )
        .bind(owner)
        .bind(&e.id)
        .bind(e.updated)
        .bind(&listing)
        .bind(expanded)
        .execute(&mut **tx)
        .await?
        .rows_affected();
        if updated > 0 {
            return Ok(Upsert::Applied);
        }
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM meetings.calendar_event WHERE owner_user_id = $1 AND event_id = $2)",
        )
        .bind(owner)
        .bind(&e.id)
        .fetch_one(&mut **tx)
        .await?;
        if exists {
            return Ok(Upsert::Stale);
        }
    }
    let detected = conference::detect(e);
    let key = detected
        .as_ref()
        .map(|c| c.key.clone())
        .or_else(|| inherit_conference.map(str::to_owned));
    let multiple = detected.as_ref().is_some_and(|c| c.multiple_links);
    let organiser = e
        .organizer
        .as_ref()
        .and_then(|o| o.email.as_deref())
        .or_else(|| {
            e.attendees
                .iter()
                .find(|a| a.organizer)
                .and_then(|a| a.email.as_deref())
        })
        .map(str::to_lowercase);
    let attendees =
        serde_json::to_value(&e.attendees).map_err(|_| Failure::Invalid("attendees"))?;
    let is_master = !e.recurrence.is_empty() && e.recurring_event_id.is_none();
    let marker = has_marker(e, markers);
    let ends_on = last_day(e);
    let timezone = e.start.as_ref().and_then(|t| t.time_zone.clone());
    let written = sqlx::query(
        "INSERT INTO meetings.calendar_event \
           (id, owner_user_id, event_id, ical_uid, recurring_event_id, original_start, status, \
            visibility, minimized, starts_at, ends_at, timezone, title, organiser_email, attendees, \
            conference_key, etag, updated, listing_id, connection_id, is_master, opt_out_marker, \
            multiple_links, account_email, expanded, ends_on, ends_on_of) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, \
                 $19, $20, $21, $22, $23, $24, $25, $26::text::date, $27) \
         ON CONFLICT (owner_user_id, event_id) DO UPDATE SET \
           ical_uid = EXCLUDED.ical_uid, recurring_event_id = EXCLUDED.recurring_event_id, \
           original_start = EXCLUDED.original_start, status = EXCLUDED.status, \
           visibility = EXCLUDED.visibility, minimized = EXCLUDED.minimized, \
           starts_at = EXCLUDED.starts_at, ends_at = EXCLUDED.ends_at, ends_on = EXCLUDED.ends_on, ends_on_of = EXCLUDED.ends_on_of, timezone = EXCLUDED.timezone, \
           title = CASE WHEN meetings.calendar_event.erasure_locked_at IS NOT NULL OR EXISTS (SELECT 1 FROM meetings.calendar_event_link l \
                  WHERE l.calendar_event_id = meetings.calendar_event.id AND l.erasure_locked_at IS NOT NULL) THEN meetings.calendar_event.title ELSE EXCLUDED.title END, \
           organiser_email = CASE WHEN meetings.calendar_event.erasure_locked_at IS NOT NULL OR EXISTS (SELECT 1 FROM meetings.calendar_event_link l \
                  WHERE l.calendar_event_id = meetings.calendar_event.id AND l.erasure_locked_at IS NOT NULL) THEN meetings.calendar_event.organiser_email \
               ELSE COALESCE(EXCLUDED.organiser_email, meetings.calendar_event.organiser_email) END, \
           attendees = CASE WHEN meetings.calendar_event.erasure_locked_at IS NOT NULL OR EXISTS (SELECT 1 FROM meetings.calendar_event_link l \
                  WHERE l.calendar_event_id = meetings.calendar_event.id AND l.erasure_locked_at IS NOT NULL) THEN meetings.calendar_event.attendees \
               ELSE EXCLUDED.attendees END, conference_key = EXCLUDED.conference_key, \
           etag = EXCLUDED.etag, updated = EXCLUDED.updated, \
           listing_id = COALESCE(EXCLUDED.listing_id, meetings.calendar_event.listing_id), \
           connection_id = EXCLUDED.connection_id, is_master = EXCLUDED.is_master, \
           opt_out_marker = EXCLUDED.opt_out_marker, multiple_links = EXCLUDED.multiple_links, \
           account_email = COALESCE(EXCLUDED.account_email, meetings.calendar_event.account_email), \
           zoom_host = CASE WHEN EXCLUDED.conference_key IS DISTINCT FROM meetings.calendar_event.conference_key \
                            THEN 'unknown' ELSE meetings.calendar_event.zoom_host END, \
           zoom_host_checked_at = CASE WHEN EXCLUDED.conference_key IS DISTINCT FROM meetings.calendar_event.conference_key \
                            THEN NULL ELSE meetings.calendar_event.zoom_host_checked_at END, \
           expanded = meetings.calendar_event.expanded AND EXCLUDED.expanded \
         WHERE meetings.calendar_event.updated IS NULL OR EXCLUDED.updated IS NULL \
            OR EXCLUDED.updated >= meetings.calendar_event.updated",
    )
    .bind(Uuid::now_v7())
    .bind(owner)
    .bind(&e.id)
    .bind(&e.ical_uid)
    .bind(&e.recurring_event_id)
    .bind(instant(e.original_start.as_ref()))
    .bind(&e.status)
    .bind(&e.visibility)
    .bind(e.minimized || e.oversized)
    .bind(instant(e.start.as_ref()))
    .bind(instant(e.end.as_ref()))
    .bind(timezone)
    .bind(&e.summary)
    .bind(organiser)
    .bind(attendees)
    .bind(key)
    .bind(&e.etag)
    .bind(e.updated)
    .bind(&listing)
    .bind(payload.connection_id)
    .bind(is_master)
    .bind(marker)
    .bind(multiple)
    .bind(account)
    .bind(expanded)
    .bind(ends_on.map(|d| d.to_string()))
    .bind(ends_on.and(e.updated))
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if written == 0 {
        // A snapshot item with an older version still proves the event exists.
        if let Some(l) = &listing {
            sqlx::query(
                "UPDATE meetings.calendar_event SET listing_id = $3 WHERE owner_user_id = $1 AND event_id = $2",
            )
            .bind(owner)
            .bind(&e.id)
            .bind(l)
            .execute(&mut **tx)
            .await?;
        }
        return Ok(Upsert::Stale);
    }
    Ok(Upsert::Applied)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(start: Option<(&str, &str)>, end: Option<(&str, &str)>) -> GoogleCalendarEvent {
        let t = |p: Option<(&str, &str)>| {
            p.map(|(k, v)| serde_json::json!({ k: v }))
                .unwrap_or(serde_json::Value::Null)
        };
        let mut v = serde_json::json!({"id": "e", "status": "confirmed", "visibility": "default"});
        if start.is_some() {
            v["start"] = t(start);
        }
        if end.is_some() {
            v["end"] = t(end);
        }
        serde_json::from_value(v).unwrap()
    }

    fn day(s: &str) -> Option<jiff::civil::Date> {
        Some(s.parse().unwrap())
    }

    #[test]
    fn the_last_day_is_the_exclusive_end_minus_one() {
        let one = ev(Some(("date", "2026-05-04")), Some(("date", "2026-05-05")));
        assert_eq!(last_day(&one), day("2026-05-04"));
        let many = ev(Some(("date", "2026-05-04")), Some(("date", "2026-05-08")));
        assert_eq!(last_day(&many), day("2026-05-07"));
        let month = ev(Some(("date", "2026-04-30")), Some(("date", "2026-06-01")));
        assert_eq!(last_day(&month), day("2026-05-31"));
    }

    #[test]
    fn a_missing_end_is_the_start_day() {
        assert_eq!(
            last_day(&ev(Some(("date", "2026-05-04")), None)),
            day("2026-05-04")
        );
    }

    #[test]
    fn unknown_when_malformed_backwards_or_timed() {
        assert_eq!(
            last_day(&ev(Some(("date", "2026-05-04")), Some(("date", "x")))),
            None
        );
        assert_eq!(
            last_day(&ev(Some(("date", "nope")), Some(("date", "2026-05-05")))),
            None
        );
        let same = ev(Some(("date", "2026-05-04")), Some(("date", "2026-05-04")));
        assert_eq!(last_day(&same), None);
        let timed = ev(
            Some(("date_time", "2026-05-04T10:00:00Z")),
            Some(("date_time", "2026-05-04T11:00:00Z")),
        );
        assert_eq!(last_day(&timed), None);
        assert_eq!(last_day(&ev(None, None)), None);
    }
}
