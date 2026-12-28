//! The guests a creation source may make people of (ADR-0126 section 6): those of a meeting that
//! was just matched, and those of the earlier meetings for an administrator's back-fill.

use std::collections::{HashMap, HashSet};

use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_crm_api::Participant;
use wrapt_db::{Db, Tx};
use wrapt_meetings_api::MeetingsError;

use super::Inputs;
use crate::SCHEMA;
use crate::deps::{GuestMeeting, MeetingsDeps};
use crate::expire::TRANSCRIPTS_KEPT;
use crate::failure::Failure;
use crate::meeting::MeetingRow;
use crate::settings::ensure_enabled;

/// Whether the source takes the guests of `row`. A private or recruiting meeting never gives a
/// record; a cancelled one or one that is to be left alone (declined, opted out) met nobody.
fn taken(row: &MeetingRow) -> bool {
    !row.is_private()
        && row.category != "candidate"
        && row.status != "cancelled"
        && row.record_decision != "skip"
        && row.merged_into.is_none()
        && row.deleted_at.is_none()
}

fn guest(email: &str, name: &str) -> Participant {
    Participant {
        email: email.to_owned(),
        display_name: Some(name.to_owned()).filter(|n| !n.trim().is_empty()),
    }
}

/// The guests of the meeting `row` as the match read it, if the source takes them.
pub(super) fn of_meeting(row: &MeetingRow, input: &Inputs) -> Option<GuestMeeting> {
    (taken(row) && !input.participants.is_empty()).then(|| GuestMeeting {
        meeting_ref: row.key(),
        project: row.project_id,
        start: start_of(row),
        guests: input
            .participants
            .iter()
            .map(|(email, name)| guest(email, name))
            .collect(),
    })
}

fn start_of(row: &MeetingRow) -> Timestamp {
    row.actual_start
        .or(row.scheduled_start)
        .unwrap_or(row.created_at)
}

/// A guest of an earlier meeting.
#[derive(Debug, Clone, PartialEq)]
pub struct EarlierGuest {
    /// The place in the list, ids only.
    pub place: String,
    /// The key of the meeting, `M-n`.
    pub meeting_ref: String,
    /// The meeting's project (ADR-0112).
    pub project: Option<Uuid>,
    /// Who it was.
    pub guest: Participant,
}

/// A page of [`earlier_guests`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EarlierGuests {
    /// The guests, by meeting.
    pub guests: Vec<EarlierGuest>,
    /// Guests of meetings past the retention period, whose addresses wait for the sweeper.
    pub outside_retention: u64,
    /// Where the next page starts; `None` at the end. A page can be empty and not the last.
    pub next: Option<String>,
}

fn place(meeting: Uuid, participant: Uuid) -> String {
    format!("{meeting}:{participant}")
}

/// The external guests of the meetings that were matched, `limit` of them looked at per page,
/// after the place `after`.
///
/// # Errors
/// Meetings is off, `after` is no place of this list, or a store failure.
pub async fn earlier_guests(
    deps: &MeetingsDeps,
    cx: &Ctx,
    after: Option<&str>,
    limit: u32,
) -> Result<EarlierGuests, MeetingsError> {
    page(deps, cx, after, limit).await.map_err(unread)
}

/// Whether `email` is still the guest at `place` of [`earlier_guests`], of a meeting the source
/// takes: not private, deleted or purged since. `tx` is a transaction in the schema of Meetings;
/// the meeting and the guest stay as they are until it ends.
///
/// # Errors
/// `place` is no place of that list, or a store failure.
pub async fn is_earlier_guest(
    tx: &mut Tx,
    place: &str,
    email: &str,
) -> Result<bool, MeetingsError> {
    still_there(tx, place, email).await.map_err(unread)
}

/// The addresses among `emails` that a guest of a meeting the source takes still has: the
/// meeting is there, and neither its retention, a purge nor an erasure blanked the guest. An
/// address is answered as Meetings writes it. A host of `emails` that stands for one in another
/// script adds every guest at such a host, because Meetings writes those as they came.
///
/// # Errors
/// A store failure.
pub async fn kept_guests(
    db: &Db,
    cx: &Ctx,
    emails: &[String],
) -> Result<Vec<String>, MeetingsError> {
    kept(db, cx, emails).await.map_err(unread)
}

async fn kept(db: &Db, cx: &Ctx, emails: &[String]) -> Result<Vec<String>, Failure> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    let mut guests: Vec<(String, Uuid)> = sqlx::query_as(
        "SELECT DISTINCT email, meeting_id FROM meetings.participant \
         WHERE email = ANY($1) AND NOT internal AND NOT is_room",
    )
    .bind(emails)
    .fetch_all(&mut *tx)
    .await?;
    if emails.iter().any(|e| e.contains("xn--")) {
        guests.extend(
            sqlx::query_as::<_, (String, Uuid)>(
                "SELECT DISTINCT email, meeting_id FROM meetings.participant \
                 WHERE octet_length(email) > char_length(email) AND NOT internal AND NOT is_room",
            )
            .fetch_all(&mut *tx)
            .await?,
        );
    }
    let ids: Vec<Uuid> = guests.iter().map(|g| g.1).collect();
    let taken: HashSet<Uuid> =
        sqlx::query_as::<_, MeetingRow>("SELECT * FROM meetings.meeting WHERE id = ANY($1)")
            .bind(&ids)
            .fetch_all(&mut *tx)
            .await?
            .into_iter()
            .filter(taken)
            .map(|m| m.id)
            .collect();
    tx.rollback().await?;
    guests.retain(|g| taken.contains(&g.1));
    Ok(guests.into_iter().map(|g| g.0).collect())
}

fn unread(error: Failure) -> MeetingsError {
    match error {
        Failure::Meetings(e) => e,
        e => {
            tracing::warn!(error = %e, "the guests of earlier meetings could not be read");
            MeetingsError::Unavailable
        }
    }
}

async fn still_there(tx: &mut Tx, place: &str, email: &str) -> Result<bool, Failure> {
    let (meeting, participant) = guest_at(place)?;
    let row: Option<MeetingRow> =
        sqlx::query_as("SELECT * FROM meetings.meeting WHERE id = $1 FOR SHARE")
            .bind(meeting)
            .fetch_optional(&mut **tx)
            .await?;
    if !row.is_some_and(|m| taken(&m)) {
        return Ok(false);
    }
    let there: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM meetings.participant WHERE id = $1 AND meeting_id = $2 AND email = $3 \
           AND NOT internal AND NOT is_room FOR SHARE",
    )
    .bind(participant)
    .bind(meeting)
    .bind(email)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(there.is_some())
}

/// The meeting and the participant of a place in the list.
fn guest_at(place: &str) -> Result<(Uuid, Uuid), Failure> {
    place
        .split_once(':')
        .and_then(|(m, p)| Some((m.parse().ok()?, p.parse().ok()?)))
        .ok_or(Failure::Invalid("no place in the list of guests"))
}

async fn page(
    deps: &MeetingsDeps,
    cx: &Ctx,
    after: Option<&str>,
    limit: u32,
) -> Result<EarlierGuests, Failure> {
    ensure_enabled(&deps.settings, cx.principal())?;
    let after = after.map(guest_at).transpose()?;
    let cutoff = TRANSCRIPTS_KEPT.cutoff_from(cx.now());
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    let rows: Vec<(Uuid, Uuid, String, String)> = sqlx::query_as(
        "SELECT p.meeting_id, p.id, p.email, p.display_name \
         FROM meetings.participant p JOIN meetings.meeting m ON m.id = p.meeting_id \
         WHERE p.email IS NOT NULL AND NOT p.internal AND NOT p.is_room \
           AND m.merged_into IS NULL AND m.deleted_at IS NULL \
           AND m.crm_state IN ('matched', 'disabled') \
           AND ($1::uuid IS NULL OR (p.meeting_id, p.id) > ($1, $2)) \
         ORDER BY p.meeting_id, p.id LIMIT $3",
    )
    .bind(after.map(|a| a.0))
    .bind(after.map(|a| a.1))
    .bind(i64::from(limit))
    .fetch_all(&mut *tx)
    .await?;
    let mut ids: Vec<Uuid> = rows.iter().map(|r| r.0).collect();
    ids.dedup();
    let meetings: HashMap<Uuid, MeetingRow> =
        sqlx::query_as::<_, MeetingRow>("SELECT * FROM meetings.meeting WHERE id = ANY($1)")
            .bind(&ids)
            .fetch_all(&mut *tx)
            .await?
            .into_iter()
            .map(|m| (m.id, m))
            .collect();
    tx.rollback().await?;
    let mut out = EarlierGuests {
        next: rows
            .last()
            .filter(|_| u32::try_from(rows.len()).is_ok_and(|n| n == limit))
            .map(|r| place(r.0, r.1)),
        ..EarlierGuests::default()
    };
    for (meeting, participant, email, name) in rows {
        let Some(row) = meetings.get(&meeting).filter(|m| taken(m)) else {
            continue;
        };
        let end = row
            .actual_end
            .or(row.scheduled_end)
            .unwrap_or_else(|| start_of(row));
        if cutoff.is_some_and(|c| end < c) {
            out.outside_retention += 1;
            continue;
        }
        out.guests.push(EarlierGuest {
            place: place(meeting, participant),
            meeting_ref: row.key(),
            project: row.project_id,
            guest: guest(&email, &name),
        });
    }
    Ok(out)
}
