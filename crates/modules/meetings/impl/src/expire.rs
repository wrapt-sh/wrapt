//! Retention (plan D19, MTG-FR-74; CC3 D9). The privacy sweeper (C15, ADR-0019 "As built (SV7)")
//! owns the schedule: `MeetingsPrivacy::expire` hands this module the cutoff of each of the six
//! `Sweeper` rules, and the functions here purge the content of the meetings, and the native
//! videos, that ended before their own class's cutoff, with the same purge as "Don't import". The
//! meeting row stays as a tombstone (title, date). A meeting under a legal hold (its own id, or
//! one of its companies) is skipped in SQL, before the batch limit, so held rows cannot starve
//! the rest. The maintenance the old daily job also did (owed task clearing and restriction)
//! lives in the recordings sweep.

use jiff::tz::TimeZone;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_meetings_api::MeetingsError;
use wrapt_privacy_api::{Cutoffs, LegalHolds};

use crate::SCHEMA;
use crate::deps::MeetingsDeps;
use crate::events::emit_updated;
use crate::failure::Failure;
use crate::meeting;
use crate::purge::{purge_content, settle_tasks};
use crate::recordings::PurgeReason;

/// How many meetings one run purges at most; the next run takes the rest.
pub(crate) const BATCH: i64 = 200;

/// The rule keys of the six sweeper rules (the registry entry, `privacy/mod.rs`).
pub(crate) const TRANSCRIPTS: &str = "meetings.transcripts";
/// How long the content of a standard meeting is kept, and with it the guests' addresses.
pub(crate) const TRANSCRIPTS_KEPT: wrapt_privacy_api::Retention =
    wrapt_privacy_api::Retention::Months(36);
pub(crate) const PRIVATE_TRANSCRIPTS: &str = "meetings.private_transcripts";
pub(crate) const CANDIDATE_TRANSCRIPTS: &str = "meetings.candidate_transcripts";
pub(crate) const RECORDINGS: &str = "meetings.recordings";
pub(crate) const PRIVATE_RECORDINGS: &str = "meetings.private_recordings";
pub(crate) const CANDIDATE_RECORDINGS: &str = "meetings.candidate_recordings";

/// The rule that blanks a purged meeting's participants (no window: it follows the purge).
pub(crate) const PARTICIPANT_AFTER_PURGE: &str = "meetings.participant_after_purge";
/// The rule for cached calendar events no meeting uses.
pub(crate) const CALENDAR_EVENT: &str = "meetings.calendar_event";
/// The rule of the moved-row log of merges (90 days).
pub(crate) const MERGE_MOVE: &str = "meetings.merge_move";

/// What one run purged, per rule.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Expired {
    /// Meetings whose content was purged, by the rule that applied (`meetings.transcripts`, ...).
    pub meetings: Vec<(&'static str, u64)>,
    /// Meetings whose videos were purged, by the rule that applied.
    pub recordings: Vec<(&'static str, u64)>,
}

impl Expired {
    /// The meetings purged over all rules.
    #[must_use]
    pub fn meetings_total(&self) -> u64 {
        self.meetings.iter().map(|(_, n)| n).sum()
    }
}

fn bump(list: &mut Vec<(&'static str, u64)>, rule: &'static str) {
    match list.iter_mut().find(|(r, _)| *r == rule) {
        Some((_, n)) => *n += 1,
        None => list.push((rule, 1)),
    }
}

/// `now` minus `months` calendar months, in UTC.
fn months_before(now: Timestamp, months: u32) -> Timestamp {
    let zoned = now.as_jiff().to_zoned(TimeZone::UTC);
    let span = jiff::Span::new().months(i64::from(months));
    zoned
        .checked_sub(span)
        .map_or(now, |z| Timestamp::from_jiff(z.timestamp()))
}

/// The cutoffs of the six rules at their registry defaults (36, 36 and 6 months for transcripts;
/// 12 months, 90 days and 6 months for videos) with the given holds. The privacy sweeper builds
/// the real ones, from the same defaults or the audited overrides; this is for callers that run
/// retention outside it (tests).
#[doc(hidden)]
#[must_use]
pub fn default_cutoffs(now: Timestamp, holds: LegalHolds) -> Cutoffs {
    let days =
        |d: i64| Timestamp::from_jiff(now.as_jiff() - jiff::SignedDuration::from_hours(24 * d));
    let before = [
        (TRANSCRIPTS, months_before(now, 36)),
        (PRIVATE_TRANSCRIPTS, months_before(now, 36)),
        (CANDIDATE_TRANSCRIPTS, months_before(now, 6)),
        (RECORDINGS, months_before(now, 12)),
        (PRIVATE_RECORDINGS, days(90)),
        (CANDIDATE_RECORDINGS, months_before(now, 6)),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    Cutoffs { now, before, holds }
}

/// Runs the six rules once with the default cutoffs and no holds; returns how many meetings'
/// content was purged.
///
/// # Errors
/// [`MeetingsError::Unavailable`] for a store failure; what was purged before it stays purged.
#[doc(hidden)]
pub async fn expire_meetings(deps: &MeetingsDeps, cx: &Ctx) -> Result<u32, MeetingsError> {
    expire_meetings_limited(deps, cx, BATCH).await
}

/// As [`expire_meetings`], with at most `batch` meetings examined per rule group.
///
/// # Errors
/// As [`expire_meetings`].
#[doc(hidden)]
pub async fn expire_meetings_limited(
    deps: &MeetingsDeps,
    cx: &Ctx,
    batch: i64,
) -> Result<u32, MeetingsError> {
    let cutoffs = default_cutoffs(cx.now(), LegalHolds::empty());
    expire_with(deps, cx, &cutoffs, batch)
        .await
        .map(|e| u32::try_from(e.meetings_total()).unwrap_or(u32::MAX))
}

/// Applies the cutoffs of the sweeper rules: the content of the meetings past their class's
/// window, then the videos past theirs. Held meetings are skipped.
///
/// # Errors
/// [`MeetingsError::Unavailable`] for a store failure; what was purged before it stays purged and
/// the next run continues.
#[doc(hidden)]
pub async fn expire_with(
    deps: &MeetingsDeps,
    cx: &Ctx,
    cutoffs: &Cutoffs,
    batch: i64,
) -> Result<Expired, MeetingsError> {
    expire_now(deps, cx, cutoffs, batch).await.map_err(|e| {
        tracing::warn!(error = %e, "retention could not finish");
        MeetingsError::Unavailable
    })
}

/// The SQL that picks the cutoff of a meeting's class: the standard or private cutoff, and for a
/// candidate interview the later of that and the candidate cutoff (the shorter window). `$1`
/// standard, `$2` private, `$3` candidate; a missing cutoff (`NULL`) means the rule did not run.
const CLASS_CUTOFF: &str = "CASE WHEN m.category = 'candidate' THEN GREATEST(\
       CASE WHEN (CASE WHEN m.privacy_manual THEN m.privacy = 'private' \
                       ELSE m.privacy = 'private' OR m.record_decision = 'import_private' END) \
            THEN $2 ELSE $1 END, $3) \
     ELSE CASE WHEN (CASE WHEN m.privacy_manual THEN m.privacy = 'private' \
                          ELSE m.privacy = 'private' OR m.record_decision = 'import_private' END) \
               THEN $2 ELSE $1 END END";

/// `$5`, the held ids: excludes a meeting that is held, or linked to a held company.
const NOT_HELD: &str = "NOT (m.id = ANY($5)) AND NOT EXISTS (SELECT 1 FROM meetings.meeting_company mc \
     WHERE mc.meeting_id = m.id AND mc.company_id = ANY($5))";

pub(crate) async fn expire_now(
    deps: &MeetingsDeps,
    cx: &Ctx,
    cutoffs: &Cutoffs,
    batch: i64,
) -> Result<Expired, Failure> {
    let standard = cutoffs.cutoff(TRANSCRIPTS);
    let private = cutoffs.cutoff(PRIVATE_TRANSCRIPTS);
    let candidate = cutoffs.cutoff(CANDIDATE_TRANSCRIPTS);
    let holds: Vec<Uuid> = cutoffs.holds.iter().collect();
    let mut out = Expired::default();

    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    // Each meeting's own cutoff is applied before the LIMIT: the effective privacy
    // is `meeting::effective_private`, and a candidate interview takes the shorter of its window
    // and the candidate window (the later cutoff).
    let sql = format!(
        "SELECT m.id, m.category, m.privacy, m.privacy_manual, m.record_decision \
         FROM meetings.meeting m \
         WHERE m.purged_at IS NULL AND m.merged_into IS NULL AND m.deleted_at IS NULL \
           AND EXISTS (SELECT 1 FROM meetings.capture c WHERE c.meeting_id = m.id \
                       AND (c.status = 'imported' OR c.content_kept)) \
           AND {NOT_HELD} \
           AND COALESCE(m.actual_end, m.scheduled_end, m.actual_start, m.scheduled_start, m.created_at) < \
               {CLASS_CUTOFF} \
         ORDER BY COALESCE(m.actual_end, m.scheduled_end, m.actual_start, m.scheduled_start, m.created_at), m.id \
         LIMIT $4"
    );
    let due: Vec<(Uuid, String, String, bool, String)> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(standard)
        .bind(private)
        .bind(candidate)
        .bind(batch)
        .bind(&holds)
        .fetch_all(&mut *tx)
        .await?;
    tx.rollback().await?;

    for (id, category, privacy, manual, decision) in due {
        let rule = if category == "candidate" {
            CANDIDATE_TRANSCRIPTS
        } else if meeting::effective_private(&privacy, manual, &decision) {
            PRIVATE_TRANSCRIPTS
        } else {
            TRANSCRIPTS
        };
        // Boxed: one meeting's purge is a long chain of transactions; keep it off this frame.
        if Box::pin(expire_one(deps, cx, id)).await? {
            bump(&mut out.meetings, rule);
        }
    }
    Box::pin(expire_recordings(deps, cx, cutoffs, batch, &mut out)).await?;
    Ok(out)
}

/// Purges the native videos past their own window (plan D8): `meetings.recordings` (12 months
/// after the recording ended), `meetings.private_recordings` (90 days, private meetings) and
/// `meetings.candidate_recordings` (the candidate window, taking the shorter of the two). Each
/// recording's window is applied in SQL before the batch limit, as for transcripts.
/// The reason is `retention`: such a recording never comes back.
async fn expire_recordings(
    deps: &MeetingsDeps,
    cx: &Ctx,
    cutoffs: &Cutoffs,
    batch: i64,
    out: &mut Expired,
) -> Result<(), Failure> {
    let holds: Vec<Uuid> = cutoffs.holds.iter().collect();
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    let sql = format!(
        "SELECT r.meeting_id, r.id, m.category, m.privacy, m.privacy_manual, m.record_decision \
         FROM meetings.recording r JOIN meetings.meeting m ON m.id = r.meeting_id \
         WHERE (r.status <> 'purged' OR r.purge_reason = 'meeting_ineligible') \
           AND {NOT_HELD} \
           AND r.ended_at < {CLASS_CUTOFF} \
         ORDER BY r.ended_at, r.id LIMIT $4"
    );
    let due: Vec<(Uuid, Uuid, String, String, bool, String)> =
        sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(cutoffs.cutoff(RECORDINGS))
            .bind(cutoffs.cutoff(PRIVATE_RECORDINGS))
            .bind(cutoffs.cutoff(CANDIDATE_RECORDINGS))
            .bind(batch)
            .bind(&holds)
            .fetch_all(&mut *tx)
            .await?;
    tx.rollback().await?;
    let mut by_meeting: Vec<(Uuid, &'static str, Vec<Uuid>)> = Vec::new();
    for (meeting, id, category, privacy, manual, decision) in due {
        let rule = if category == "candidate" {
            CANDIDATE_RECORDINGS
        } else if meeting::effective_private(&privacy, manual, &decision) {
            PRIVATE_RECORDINGS
        } else {
            RECORDINGS
        };
        match by_meeting.iter_mut().find(|(m, _, _)| *m == meeting) {
            Some((_, _, ids)) => ids.push(id),
            None => by_meeting.push((meeting, rule, vec![id])),
        }
    }
    for (meeting, rule, ids) in by_meeting {
        let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
        // Retention is privacy maintenance: the purge fence does not stop it.
        crate::fence::exempt(&mut tx).await?;
        // The meeting first, as a merge or a fetch locks them.
        meeting::load(&mut tx, meeting, true).await?;
        crate::recordings::purge_rows(deps, &mut tx, cx, meeting, &ids, PurgeReason::Retention)
            .await?;
        tx.commit().await?;
        crate::recordings::settle_meeting(deps, meeting).await;
        bump(&mut out.recordings, rule);
    }
    Ok(())
}

/// Purges one meeting in its own transaction; `false` when someone got there first.
pub(crate) async fn expire_one(deps: &MeetingsDeps, cx: &Ctx, id: Uuid) -> Result<bool, Failure> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    // Retention is privacy maintenance: the purge fence does not stop it.
    crate::fence::exempt(&mut tx).await?;
    let row = meeting::load(&mut tx, id, true).await?;
    if row.purged_at.is_some() {
        tx.rollback().await?;
        return Ok(false);
    }
    purge_content(deps, &mut tx, cx, id, PurgeReason::Retention).await?;
    blank_participants(&mut tx, id).await?;
    sqlx::query(
        "UPDATE meetings.meeting SET purged_at = $2, insights_state = 'none', \
           primary_capture_id = NULL WHERE id = $1",
    )
    .bind(id)
    .bind(cx.now())
    .execute(&mut *tx)
    .await?;
    meeting::refresh_acl(deps, &mut tx, id).await?;
    crate::write::touch(&mut tx, cx, id).await?;
    emit_updated(deps, &mut tx, id, &["expired"]).await?;
    tx.commit().await?;
    crate::recordings::settle_meeting(deps, id).await;
    settle_tasks(deps, id).await;
    Ok(true)
}

/// What a purged meeting's participants show instead of a name. The staff id (`user_id`), the
/// role and the flags stay: they are not personal on their own and keep the meeting shell visible.
const BLANK_NAME: &str = "Participant";

/// A participant row that still carries personal fields. A row an erasure made "External
/// participant #n" (it has `external_n`) is already blank and keeps its number.
const NEEDS_BLANKING: &str = "external_n IS NULL AND (display_name <> 'Participant' \
     OR email IS NOT NULL OR person_name IS NOT NULL OR person_ref IS NOT NULL \
     OR external_key IS NOT NULL)";

/// Blanks the personal fields of one meeting's participants (retention plan D6), in the purge's
/// transaction. Returns how many rows changed.
pub(crate) async fn blank_participants(tx: &mut Tx, meeting: Uuid) -> Result<u64, Failure> {
    let sql = format!(
        "UPDATE meetings.participant SET display_name = $2, email = NULL, person_name = NULL, \
           person_ref = NULL, external_key = NULL \
         WHERE meeting_id = $1 AND {NEEDS_BLANKING}"
    );
    Ok(sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(meeting)
        .bind(BLANK_NAME)
        .execute(&mut **tx)
        .await?
        .rows_affected())
}

/// The most meetings one catch-up statement blanks.
const BLANK_BATCH: i64 = 200;
/// The most statements one run makes, so a run ends in bounded time.
const BLANK_ROUNDS: u32 = 50;

/// Blanks the participants of meetings purged before participants were blanked with the purge
/// (retention plan D6). Held meetings (their own id, or a held company) are skipped. Returns the
/// number of participant rows blanked; the next run continues past the round limit.
///
/// # Errors
/// A store failure; what was blanked stays blanked.
pub(crate) async fn blank_purged_participants(
    deps: &MeetingsDeps,
    cx: &Ctx,
    holds: &[Uuid],
) -> Result<u64, Failure> {
    let mut total = 0;
    for _ in 0..BLANK_ROUNDS {
        let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
        // Retention is privacy maintenance: the purge fence does not stop it.
        crate::fence::exempt(&mut tx).await?;
        // The unqualified columns of `NEEDS_BLANKING` resolve to the participant in both places.
        let not_held = NOT_HELD.replace("$5", "$1");
        let sql = format!(
            "WITH due AS (SELECT m.id FROM meetings.meeting m \
               WHERE m.purged_at IS NOT NULL AND {not_held} \
                 AND EXISTS (SELECT 1 FROM meetings.participant p \
                             WHERE p.meeting_id = m.id AND {NEEDS_BLANKING}) \
               ORDER BY m.purged_at, m.id LIMIT $3 FOR UPDATE OF m SKIP LOCKED) \
             UPDATE meetings.participant SET display_name = $2, email = NULL, \
               person_name = NULL, person_ref = NULL, external_key = NULL \
             WHERE meeting_id IN (SELECT id FROM due) AND {NEEDS_BLANKING}"
        );
        let done = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(holds)
            .bind(BLANK_NAME)
            .bind(BLANK_BATCH)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        tx.commit().await?;
        total += done;
        if done == 0 {
            break;
        }
    }
    Ok(total)
}

/// Deletes the cached calendar events that ended before `cutoff` (an all-day event: whose last day
/// ended more than 36 hours before it, so that no time zone is still inside that day) and that nothing uses (retention
/// plan D6): no `calendar_event_link` row (the only reference to an event), no erasure marker (a
/// marked row must stay so a later sync cannot write the erased content back), and not a live
/// recurring series master (the nightly extension and the resync read it). A row with neither an
/// end nor a dated last day stays, and so does an all-day row whose date was derived from an older
/// version than the stored one (`ends_on_of` differs from `updated`: a previous binary rewrote
/// it). Legal holds name meetings and companies,
/// and an unlinked cache row belongs to no meeting, so holds do not apply.
///
/// Returns how many rows went; the next run continues past the batch limit.
///
/// # Errors
/// A store failure; what was deleted stays deleted.
pub(crate) async fn expire_calendar_events(
    deps: &MeetingsDeps,
    cx: &Ctx,
    cutoff: Timestamp,
) -> Result<u64, Failure> {
    let mut total = 0;
    // The all-day arm compares the date with the cutoff minus 36 hours, as a bound, so the index
    // on `ends_on` gives a range.
    let all_day_cutoff =
        Timestamp::from_jiff(cutoff.as_jiff() - jiff::SignedDuration::from_hours(36));
    for arm in [Arm::Timed, Arm::AllDay] {
        let sql: &'static str = match arm {
            Arm::Timed => {
                "WITH due AS (SELECT e.id FROM meetings.calendar_event e \
                   WHERE e.ends_at < $1 AND e.erasure_locked_at IS NULL \
                     AND NOT (e.is_master AND e.status <> 'cancelled') \
                     AND NOT EXISTS (SELECT 1 FROM meetings.calendar_event_link l \
                                     WHERE l.calendar_event_id = e.id) \
                   ORDER BY e.ends_at, e.id LIMIT $2 FOR UPDATE OF e SKIP LOCKED) \
                 DELETE FROM meetings.calendar_event WHERE id IN (SELECT id FROM due)"
            }
            Arm::AllDay => {
                "WITH due AS (SELECT e.id FROM meetings.calendar_event e \
                   WHERE e.ends_at IS NULL AND e.ends_on IS NOT NULL \
                     AND e.ends_on_of IS NOT DISTINCT FROM e.updated \
                     AND e.ends_on < ($1 AT TIME ZONE 'UTC') \
                     AND e.erasure_locked_at IS NULL \
                     AND NOT (e.is_master AND e.status <> 'cancelled') \
                     AND NOT EXISTS (SELECT 1 FROM meetings.calendar_event_link l \
                                     WHERE l.calendar_event_id = e.id) \
                   ORDER BY e.ends_on, e.id LIMIT $2 FOR UPDATE OF e SKIP LOCKED) \
                 DELETE FROM meetings.calendar_event WHERE id IN (SELECT id FROM due)"
            }
        };
        let bound = match arm {
            Arm::Timed => cutoff,
            Arm::AllDay => all_day_cutoff,
        };
        for _ in 0..wrapt_db::retention::MAX_BATCHES {
            let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
            crate::fence::exempt(&mut tx).await?;
            let gone = sqlx::query(sql)
                .bind(bound)
                .bind(wrapt_db::retention::BATCH)
                .execute(&mut *tx)
                .await?
                .rows_affected();
            tx.commit().await?;
            total += gone;
            if i64::try_from(gone).unwrap_or(i64::MAX) < wrapt_db::retention::BATCH {
                break;
            }
        }
    }
    Ok(total)
}

/// Deletes the moved-row log of merges older than `cutoff`, skipping rows of a meeting or a merged
/// record a legal hold covers; returns how many it deleted.
pub(crate) async fn expire_merge_moves(
    deps: &MeetingsDeps,
    cx: &Ctx,
    cutoff: Timestamp,
    holds: &[Uuid],
) -> Result<u64, Failure> {
    let mut total = 0;
    for _ in 0..wrapt_db::retention::MAX_BATCHES {
        let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
        crate::fence::exempt(&mut tx).await?;
        let gone = sqlx::query(
            "WITH due AS (SELECT merge_record_id, table_name, meeting_id, row_id FROM meetings.merge_move \
               WHERE at < $1 AND NOT (meeting_id = ANY($2) OR entity_ids && $2) \
               ORDER BY at LIMIT $3 FOR UPDATE SKIP LOCKED) \
             DELETE FROM meetings.merge_move m USING due \
             WHERE m.merge_record_id = due.merge_record_id AND m.table_name = due.table_name \
               AND m.meeting_id = due.meeting_id AND m.row_id = due.row_id",
        )
        .bind(cutoff)
        .bind(holds)
        .bind(wrapt_db::retention::BATCH)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        total += gone;
        if i64::try_from(gone).unwrap_or(i64::MAX) < wrapt_db::retention::BATCH {
            break;
        }
    }
    Ok(total)
}

/// The two kinds of expired cached event: timed (`ends_at`) and all-day (`ends_on`).
#[derive(Clone, Copy)]
enum Arm {
    Timed,
    AllDay,
}

/// Maintenance the recordings sweep runs (it was the daily retention job's tail): meetings whose
/// purge could not finish with Tasks (it was down) try again, and task restrictions still owed
/// are queued.
pub(crate) async fn sweep_pending(deps: &MeetingsDeps) -> Result<(), Failure> {
    let system = Ctx::system("meetings.recordings", deps.clock.clone());
    let mut tx = Tx::begin(&deps.db, SCHEMA, &system).await?;
    let pending: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT a.meeting_id FROM meetings.action_item a \
         JOIN meetings.meeting m ON m.id = a.meeting_id \
         WHERE a.c1_pending = 'clear' \
            OR (a.c1_pending = 'dismiss' AND (m.purged_at IS NOT NULL \
                OR m.deleted_at IS NOT NULL OR m.record_decision = 'skip')) LIMIT 200",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    for meeting in pending {
        settle_tasks(deps, meeting).await;
    }
    // Task restrictions still owed after the job's attempts ran out.
    let mut tx = Tx::begin(&deps.db, SCHEMA, &system).await?;
    let owed: Vec<(Uuid, Timestamp)> = sqlx::query_as(
        "SELECT id, tasks_restrict_due_at FROM meetings.meeting \
         WHERE tasks_restrict_due_at IS NOT NULL ORDER BY tasks_restrict_due_at LIMIT 200",
    )
    .fetch_all(&mut *tx)
    .await?;
    for (meeting, due) in owed {
        crate::derived::enqueue_restriction(deps, &mut tx, meeting, due).await?;
    }
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn months_count_on_the_calendar() {
        let now: Timestamp = "2026-10-31T12:00:00Z".parse().unwrap();
        assert_eq!(
            months_before(now, 6),
            "2026-04-30T12:00:00Z".parse().unwrap(),
            "a month shorter than the day clamps"
        );
        assert_eq!(
            months_before(now, 36),
            "2023-10-31T12:00:00Z".parse().unwrap()
        );
    }
}
