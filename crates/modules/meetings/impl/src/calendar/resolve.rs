//! Identity for calendar events (plan D4, ADR-0046 "Identity and dedupe"): finds or creates the
//! meeting of one cached event copy, merges meetings that prove to be one occurrence, and
//! applies what the calendar says to the meeting: title and times, people, rules, status,
//! classification and the events.

use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_jobs::JobError;
use wrapt_meetings_api::events::{
    MEETING_CANCELLED, MEETING_RECORDING_SKIPPED, MEETING_SCHEDULED, MeetingAclChangedV1,
    MeetingCancelledV1, MeetingRecordingSkippedV2, MeetingScheduledV1,
};
use wrapt_meetings_api::{DecisionReason, MeetingCategory};

use super::cache::{self, CalRow};
use super::merge;
use crate::SCHEMA;
use crate::acl::{AclInput, meeting_acl};
use crate::deps::MeetingsDeps;
use crate::events::{emit, emit_updated};
use crate::failure::Failure;
use crate::import::{self, Incoming, Slot};
use crate::meeting::{self, MeetingRow, effective_private, privacy_of};
use crate::people::{self, ParticipantRole, Person, Response};
use crate::projects::MeetingProjects;
use crate::repo::{CreatedFrom, NewMeeting, create_meeting};
use crate::rules::{
    self, CalendarFacts, Invitee, ManualDecision, OptOutAction, RuleInputs, RuleSettings,
};
use crate::settings::{
    IMPORT_HOSTED_BY_OTHERS, KEYWORDS, OPT_OUT_ACTION, OPT_OUT_MARKERS, ensure_enabled,
};

/// The invitees the rules look at: everyone invited with an address, rooms excluded.
pub(crate) fn invitees_of(persons: &[Person]) -> Vec<Invitee> {
    persons
        .iter()
        .filter(|p| {
            !p.is_room
                && matches!(
                    p.role,
                    ParticipantRole::Organiser | ParticipantRole::Invitee
                )
        })
        .map(|p| Invitee {
            internal: p.internal,
            declined: p.response == Response::Declined,
        })
        .collect()
}

/// What the cached copies of a meeting (and of `event_id`, not yet linked) say: whether some
/// live copy is private or confidential, and whether some live copy carries an opt-out marker.
/// `None` when the calendar knows nothing of the meeting.
pub(crate) async fn linked_flags(
    tx: &mut Tx,
    meeting: Option<Uuid>,
    event_id: Option<&str>,
) -> Result<Option<(bool, bool)>, Failure> {
    let row: (Option<bool>, Option<bool>, i64) = sqlx::query_as(
        "SELECT bool_or(e.visibility IN ('private', 'confidential') AND e.status <> 'cancelled'), \
                bool_or(e.opt_out_marker AND e.status <> 'cancelled'), count(*) \
         FROM meetings.calendar_event e \
         WHERE ($1::uuid IS NOT NULL AND e.id IN \
                  (SELECT calendar_event_id FROM meetings.calendar_event_link WHERE meeting_id = $1)) \
            OR ($2::text IS NOT NULL AND e.event_id = $2)",
    )
    .bind(meeting)
    .bind(event_id)
    .fetch_one(&mut **tx)
    .await?;
    Ok((row.2 > 0).then(|| (row.0.unwrap_or(false), row.1.unwrap_or(false))))
}

async fn copies_of(tx: &mut Tx, meeting: Uuid) -> Result<Vec<CalRow>, Failure> {
    Ok(sqlx::query_as(
        "SELECT e.* FROM meetings.calendar_event e \
         JOIN meetings.calendar_event_link l ON l.calendar_event_id = e.id \
         WHERE l.meeting_id = $1 ORDER BY e.updated NULLS LAST, e.id",
    )
    .bind(meeting)
    .fetch_all(&mut **tx)
    .await?)
}

/// Links the cached copies of `event_id` to `meeting` (a note made the meeting first) and lets
/// the calendar's title, times and conference lead.
pub(crate) async fn adopt_cached_copies(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    meeting: Uuid,
    event_id: &str,
) -> Result<(), Failure> {
    let linked = sqlx::query(
        "INSERT INTO meetings.calendar_event_link (calendar_event_id, meeting_id) \
         SELECT id, $1 FROM meetings.calendar_event WHERE event_id = $2 \
         ON CONFLICT (calendar_event_id) DO NOTHING",
    )
    .bind(meeting)
    .bind(event_id)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if linked > 0 {
        let row = meeting::load(tx, meeting, true).await?;
        let copies = copies_of(tx, meeting).await?;
        sync_fields(deps, tx, &row, &copies).await?;
    }
    Ok(())
}

/// Applies the cached calendar copies of `event_id` to `meeting` inside the caller's transaction,
/// as the resolver job would, for a caller that must not release the meeting before the calendar
/// has spoken (the classify job). `None` when no copy is cached. The caller holds the
/// lock of the event key and the meeting row.
pub(crate) async fn apply_cached(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    cx: &Ctx,
    meeting: Uuid,
    event_id: &str,
    connected: &[UserId],
) -> Result<Option<After>, Failure> {
    adopt_cached_copies(deps, tx, meeting, event_id).await?;
    let linked: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM meetings.calendar_event_link WHERE meeting_id = $1",
    )
    .bind(meeting)
    .fetch_one(&mut **tx)
    .await?;
    if linked == 0 {
        return Ok(None);
    }
    Ok(Some(
        apply(deps, tx, cx, meeting, How::default(), connected).await?,
    ))
}

/// The organiser's copy among `copies`: the copy of the account whose address is the
/// organiser's.
fn is_organisers_copy(copy: &CalRow, organiser: Option<&str>) -> bool {
    match (copy.account_email.as_deref(), organiser) {
        (Some(a), Some(o)) => a.eq_ignore_ascii_case(o),
        _ => false,
    }
}

/// The organiser's email: the first copy that names one, the organiser's own first.
fn organiser_of(copies: &[CalRow], stored: Option<&str>) -> Option<String> {
    copies
        .iter()
        .filter(|c| !c.minimized)
        .find_map(|c| c.organiser_email.clone())
        .or_else(|| copies.iter().find_map(|c| c.organiser_email.clone()))
        .or_else(|| stored.map(str::to_owned))
}

/// The copy the meeting follows: the organiser's live copy, else the earliest-updated live copy
/// (every copy when none is live).
fn primary_copy<'a>(copies: &'a [CalRow], organiser: Option<&str>) -> Option<&'a CalRow> {
    let live: Vec<&CalRow> = copies.iter().filter(|c| !c.cancelled()).collect();
    let pool: Vec<&CalRow> = if live.is_empty() {
        copies.iter().collect()
    } else {
        live
    };
    pool.iter()
        .find(|c| is_organisers_copy(c, organiser))
        .copied()
        .or_else(|| pool.first().copied())
}

/// Whether the calendar says the meeting is off: the organiser's copy is cancelled, or every
/// copy is. One person declining or removing their own copy cancels nothing.
fn calendar_cancelled(copies: &[CalRow], organiser: Option<&str>) -> bool {
    if copies.is_empty() {
        return false;
    }
    copies.iter().all(CalRow::cancelled)
        || copies
            .iter()
            .any(|c| c.cancelled() && is_organisers_copy(c, organiser))
}

/// What the copies say, written onto the meeting row: title, times, conference, series,
/// organiser and hosting. Returns nothing; callers compare the rows before and after.
async fn sync_fields(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    row: &MeetingRow,
    copies: &[CalRow],
) -> Result<(), Failure> {
    let organiser = organiser_of(copies, None);
    let Some(primary) = primary_copy(copies, organiser.as_deref()) else {
        return Ok(());
    };
    let live: Vec<&CalRow> = copies.iter().filter(|c| !c.cancelled()).collect();
    let titled = std::iter::once(primary)
        .chain(live.iter().copied())
        .filter(|c| !c.minimized)
        .find_map(|c| c.title.clone().filter(|t| !t.trim().is_empty()));
    let key = std::iter::once(primary)
        .chain(copies.iter())
        .find_map(|c| c.conference_key.clone());
    let platform = key
        .as_deref()
        .and_then(|k| k.split(':').next())
        .filter(|p| matches!(*p, "meet" | "zoom"))
        .map(str::to_owned);
    let hosted = organiser
        .as_deref()
        .map(|o| people::is_internal_email(o, &deps.identity.config().workspace_domains));
    // A series takes the project of the meeting that creates it (plan decision 4).
    let meeting_project: Option<Uuid> =
        sqlx::query_scalar("SELECT project_id FROM meetings.meeting WHERE id = $1")
            .bind(row.id)
            .fetch_optional(&mut **tx)
            .await?
            .flatten();
    let series = match (&primary.recurring_event_id, &primary.ical_uid) {
        (Some(master), Some(ical)) => Some(
            super::series::ensure_series(
                tx,
                ical,
                Some(master),
                titled.as_deref(),
                organiser.as_deref(),
                meeting_project,
            )
            .await?,
        ),
        _ => None,
    };
    let multiple = copies.iter().any(|c| c.multiple_links);
    sqlx::query(
        "UPDATE meetings.meeting SET \
           title = COALESCE(NULLIF(left($2, 255), ''), title), \
           scheduled_start = COALESCE($3, scheduled_start), scheduled_end = COALESCE($4, scheduled_end), \
           timezone = COALESCE($5, timezone), conference_key = COALESCE($6, conference_key), \
           platform = COALESCE($7, platform), ical_uid = COALESCE($8, ical_uid), \
           original_start = COALESCE($9, original_start), \
           organiser_email = COALESCE($10, organiser_email), hosted_by_us = COALESCE($11, hosted_by_us), \
           series_id = COALESCE($12, series_id), multiple_links = $13 \
         WHERE id = $1",
    )
    .bind(row.id)
    .bind(titled)
    .bind(primary.starts_at)
    .bind(primary.ends_at)
    .bind(&primary.timezone)
    .bind(key)
    .bind(platform)
    .bind(&primary.ical_uid)
    .bind(primary.original_start)
    .bind(&organiser)
    .bind(hosted)
    .bind(series)
    .bind(multiple)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

fn response_of(status: Option<&str>) -> Response {
    match status {
        Some("accepted") => Response::Accepted,
        Some("declined") => Response::Declined,
        Some("tentative") => Response::Tentative,
        Some("needsAction") => Response::NeedsAction,
        _ => Response::Unknown,
    }
}

/// People of the copies into `slots`: every live, non-minimised copy, the primary last so its
/// answers win.
fn merge_copy_people(
    slots: &mut Vec<Slot>,
    dir: &import::Directory,
    copies: &[CalRow],
    primary: Option<&CalRow>,
    organiser: Option<&str>,
) {
    let mut ordered: Vec<&CalRow> = copies
        .iter()
        .filter(|c| !c.minimized && !c.cancelled())
        .collect();
    ordered.sort_by_key(|c| primary.is_some_and(|p| p.id == c.id));
    for copy in ordered {
        if let Some(o) = organiser {
            import::merge_in(
                slots,
                dir,
                &Incoming {
                    email: o,
                    name: "",
                    role: ParticipantRole::Organiser,
                    attended: false,
                },
            );
        }
        let attendees: Vec<wrapt_integrations_api::events::GoogleAttendee> =
            serde_json::from_value(copy.attendees.clone()).unwrap_or_default();
        for a in attendees {
            let Some(email) = a.email.as_deref() else {
                continue;
            };
            let role = if a.organizer || organiser.is_some_and(|o| o.eq_ignore_ascii_case(email)) {
                ParticipantRole::Organiser
            } else {
                ParticipantRole::Invitee
            };
            import::merge_in(
                slots,
                dir,
                &Incoming {
                    email,
                    name: a.display_name.as_deref().unwrap_or(""),
                    role,
                    attended: false,
                },
            );
            let email = email.trim().to_lowercase();
            if let Some(slot) = slots
                .iter_mut()
                .find(|s| s.person.email.as_deref() == Some(email.as_str()))
            {
                slot.person.response = response_of(a.response_status.as_deref());
                slot.person.is_room |= a.resource;
            }
        }
    }
}

/// What a caller does after the transaction commits.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct After {
    /// Imported content was purged: tell Tasks.
    pub purged: bool,
}

/// What the call knows about how it reached the meeting.
#[derive(Debug, Default, Clone, Copy)]
struct How {
    created: bool,
    merged: bool,
    primary_changed: bool,
}

#[allow(clippy::too_many_lines)]
async fn apply(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    cx: &Ctx,
    id: Uuid,
    how: How,
    connected: &[UserId],
) -> Result<After, Failure> {
    let now = cx.now();
    let before = meeting::load(tx, id, true).await?;
    let copies = copies_of(tx, id).await?;
    let had_content = meeting::has_content(tx, id).await?;
    sync_fields(deps, tx, &before, &copies).await?;

    // People.
    let organiser = organiser_of(&copies, before.organiser_email.as_deref());
    let primary = primary_copy(&copies, organiser.as_deref());
    let mut slots = import::load_slots(tx, id).await?;
    let fingerprint_before = import::people_fingerprint(&slots);
    let mut emails: Vec<String> = slots
        .iter()
        .filter_map(|s| s.person.email.clone())
        .collect();
    emails.extend(organiser.iter().cloned());
    for c in copies.iter().filter(|c| !c.minimized) {
        let a: Vec<wrapt_integrations_api::events::GoogleAttendee> =
            serde_json::from_value(c.attendees.clone()).unwrap_or_default();
        emails.extend(a.into_iter().filter_map(|a| a.email));
    }
    let dir = import::directory(deps, &emails).await?;
    // A purged meeting's participants were blanked (retention plan D6): the calendar copy still
    // lists the attendees, so merging and persisting them would bring names and emails back as
    // new rows. Its title and times are calendar metadata and keep reconciling.
    if before.purged_at.is_none() {
        merge_copy_people(&mut slots, &dir, &copies, primary, organiser.as_deref());
        import::persist_slots(tx, id, &slots).await?;
    }
    let participants_changed = import::people_fingerprint(&slots) != fingerprint_before;
    let persons: Vec<Person> = slots
        .iter()
        .filter(|s| s.person.email.is_some())
        .map(|s| s.person.clone())
        .collect();

    // Kind, category, owner, hosting.
    let staff = import::staff(deps).await?;
    let kind = people::meeting_kind(&persons);
    let manual_category = Some(&before)
        .filter(|m| m.category_manual)
        .and_then(|m| MeetingCategory::parse(&m.category));
    let category = people::keep_crm_category(
        kind,
        &before.category,
        people::category(kind, &persons, &staff, manual_category),
    );
    let note_owner: Option<Uuid> = sqlx::query_scalar(
        "SELECT owner_user_id FROM meetings.capture WHERE meeting_id = $1 AND status = 'imported' \
         ORDER BY COALESCE(note_created_at, created_at), id LIMIT 1",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?
    .flatten();
    let owner =
        people::meeting_owner(&persons, note_owner.map(UserId::from_uuid)).map(|u| u.as_uuid());
    let hosted_by_us = organiser.as_deref().map_or(before.hosted_by_us, |o| {
        people::is_internal_email(o, &dir.domains)
    });
    // A Zoom meeting is ours when our Zoom account has it (plan D7); until Zoom has said, the
    // organiser's domain decides.
    let hosted_by_us = copies
        .iter()
        .filter(|c| {
            c.conference_key
                .as_deref()
                .is_some_and(|k| k.starts_with("zoom:"))
        })
        .find_map(|c| match c.zoom_host.as_str() {
            "ours" => Some(true),
            "foreign" => Some(false),
            _ => None,
        })
        .unwrap_or(hosted_by_us);

    // Rules (plan D6) with what the calendar adds.
    let manual = match (
        before.record_decision.as_str(),
        before.decision_reason.as_deref(),
    ) {
        ("skip", Some("manual_skip")) => Some(ManualDecision::ManualSkip),
        ("skip", Some("objection")) => Some(ManualDecision::Objection),
        _ => None,
    };
    let live: Vec<&CalRow> = copies.iter().filter(|c| !c.cancelled()).collect();
    let title_now: String = sqlx::query_scalar("SELECT title FROM meetings.meeting WHERE id = $1")
        .bind(id)
        .fetch_one(&mut **tx)
        .await?;
    let decision = rules::decide(&RuleInputs {
        manual,
        title: Some(title_now),
        description: None,
        humans_internal: persons
            .iter()
            .filter(|p| !p.is_room)
            .map(|p| p.internal)
            .collect(),
        hosted_by_us,
        calendar: Some(CalendarFacts {
            private: live.iter().any(|c| c.private()),
            opt_out_marker: live.iter().any(|c| c.opt_out_marker),
            invitees: invitees_of(&persons),
        }),
        settings: RuleSettings {
            opt_out_markers: deps.settings.get(&OPT_OUT_MARKERS).0,
            opt_out_action: OptOutAction::from_setting(&deps.settings.get(&OPT_OUT_ACTION)),
            import_hosted_by_others: deps.settings.get(&IMPORT_HOSTED_BY_OTHERS),
            keywords: deps.settings.get(&KEYWORDS).0,
        },
        series: crate::series::rules_of(tx, id).await?,
    });
    let (record_decision, decision_reason) = if manual.is_some() {
        (
            before.record_decision.clone(),
            before.decision_reason.clone(),
        )
    } else {
        (
            decision.decision.as_str().to_owned(),
            decision.reason.map(|r| r.as_str().to_owned()),
        )
    };
    let skipped = record_decision == "skip";
    let was_private = before.is_private();
    let private = effective_private(&before.privacy, before.privacy_manual, &record_decision);

    // Status.
    let cancelled = calendar_cancelled(&copies, organiser.as_deref());
    let after_times: (Option<Timestamp>, Option<Timestamp>) =
        sqlx::query_as("SELECT scheduled_start, scheduled_end FROM meetings.meeting WHERE id = $1")
            .bind(id)
            .fetch_one(&mut **tx)
            .await?;
    let status = if had_content && !skipped {
        "imported"
    } else if had_content {
        before.status.as_str()
    } else if cancelled {
        "cancelled"
    } else if after_times.1.is_some_and(|end| end > now) {
        "scheduled"
    } else {
        "awaiting_notes"
    };

    // Classification: the calendar has said what it knows (plan D3a).
    let classified_now = !before.classified();
    let cur = before.insights_state.as_str();
    let insights_state = if skipped {
        if cur == "awaiting_classification" {
            "none"
        } else {
            cur
        }
    } else if cur == "awaiting_classification" {
        if private { "waiting_eu_route" } else { "none" }
    } else if private && matches!(cur, "none" | "queued" | "running" | "failed") {
        "waiting_eu_route"
    } else if !private && cur == "waiting_eu_route" {
        "none"
    } else {
        cur
    };

    sqlx::query(
        "UPDATE meetings.meeting SET owner_user_id = $2, hosted_by_us = $3, kind = $4, category = $5, \
           record_decision = $6, decision_reason = $7, status = $8, insights_state = $9, \
           version = version + 1, updated_at = $10, crm_fact_version = crm_fact_version + 1 \
         WHERE id = $1",
    )
    .bind(id)
    .bind(owner)
    .bind(hosted_by_us)
    .bind(kind.as_str())
    .bind(category.as_str())
    .bind(&record_decision)
    .bind(&decision_reason)
    .bind(status)
    .bind(insights_state)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    if skipped {
        // A skipped meeting has no right to a native video (CC1b D8).
        crate::recordings::purge_for_meeting(
            deps,
            tx,
            cx,
            id,
            crate::recordings::PurgeReason::MeetingIneligible,
        )
        .await?;
    }
    meeting::refresh_acl(deps, tx, id).await?;

    let mut after = After::default();
    if skipped && had_content {
        crate::purge::purge_content(
            deps,
            tx,
            cx,
            id,
            crate::recordings::PurgeReason::MeetingIneligible,
        )
        .await?;
        // What it exposed is gone: the meeting is calendar metadata again.
        meeting::refresh_acl(deps, tx, id).await?;
        after.purged = true;
    }
    if !skipped && had_content && (classified_now || (was_private && !private)) {
        meeting::start_process(deps, tx, cx, id, "calendar").await?;
    }
    if how.primary_changed && !skipped {
        meeting::start_process(deps, tx, cx, id, "merge").await?;
    }

    // Events, with the meeting's final ACL.
    let now_row = meeting::load(tx, id, false).await?;
    let facts = meeting::facts(tx, id).await?;
    if how.created {
        let series_id: Option<Uuid> =
            sqlx::query_scalar("SELECT series_id FROM meetings.meeting WHERE id = $1")
                .bind(id)
                .fetch_one(&mut **tx)
                .await?;
        emit(
            deps,
            tx,
            &facts,
            MEETING_SCHEDULED,
            &MeetingScheduledV1 {
                meeting_id: id,
                meeting: facts.key(),
                scheduled_start: now_row.scheduled_start,
                scheduled_end: now_row.scheduled_end,
                platform: now_row.platform.clone(),
                series_id,
                kind: facts.kind,
                category: facts.category.into(),
                visibility: facts.privacy,
                title: facts.event_title(),
            },
        )
        .await?;
    } else {
        let mut fields: Vec<&str> = Vec::new();
        if now_row.title != before.title {
            fields.push("title");
        }
        if now_row.scheduled_start != before.scheduled_start
            || now_row.scheduled_end != before.scheduled_end
        {
            fields.push("scheduled_time");
        }
        if now_row.conference_key != before.conference_key {
            fields.push("conference");
        }
        if participants_changed || how.merged {
            fields.push("participants");
        }
        if now_row.category != before.category {
            fields.push("category");
        }
        if now_row.series_id != before.series_id {
            fields.push("series");
        }
        if how.merged {
            fields.push("merged");
        }
        if how.primary_changed {
            fields.push("primary_capture");
        }
        if !fields.is_empty() {
            emit_updated(deps, tx, id, &fields).await?;
        }
    }
    if before.status != "cancelled" && status == "cancelled" {
        emit(
            deps,
            tx,
            &facts,
            MEETING_CANCELLED,
            &MeetingCancelledV1 {
                meeting_id: id,
                meeting: facts.key(),
                scheduled_start: now_row.scheduled_start,
                kind: facts.kind,
                visibility: facts.privacy,
                title: facts.event_title(),
            },
        )
        .await?;
    }
    if before.record_decision != "skip" && skipped {
        emit(
            deps,
            tx,
            &facts,
            MEETING_RECORDING_SKIPPED,
            &MeetingRecordingSkippedV2 {
                meeting_id: id,
                meeting: facts.key(),
                reason: decision
                    .reason
                    .or_else(|| DecisionReason::parse(decision_reason.as_deref().unwrap_or("")))
                    .unwrap_or(DecisionReason::ManualSkip),
                capture_id: None,
                kind: facts.kind,
            },
        )
        .await?;
    }
    if had_content && was_private != private {
        emit(
            deps,
            tx,
            &facts,
            wrapt_meetings_api::events::MEETING_ACL_CHANGED,
            &MeetingAclChangedV1 {
                meeting_id: id,
                meeting: facts.key(),
                from: privacy_of(was_private),
                to: privacy_of(private),
                changed_by: cx.actor().user_id().as_uuid(),
                kind: facts.kind,
            },
        )
        .await?;
        if private {
            // Persisted with the transition: a Tasks outage cannot lose it.
            crate::derived::owe_restriction(deps, tx, cx, id).await?;
        }
    }
    if had_content && !skipped {
        super::connect::prompt_missing(deps, tx, id, connected).await?;
    }
    Ok(after)
}

/// The overlap rule of ADR-0046 K2: the start within 15 minutes, or an overlap of at least half
/// the shorter interval.
const CANDIDATES: &str = "\
SELECT m.id, m.created_at, m.number FROM meetings.meeting m \
WHERE m.merged_into IS NULL AND ( \
  m.id IN (SELECT l.meeting_id FROM meetings.calendar_event_link l \
           JOIN meetings.calendar_event e ON e.id = l.calendar_event_id \
           WHERE e.id = $1 OR e.event_id = $2 \
              OR ($3::text IS NOT NULL AND e.ical_uid = $3 AND e.original_start IS NOT DISTINCT FROM $4)) \
  OR m.source_event_id = $2 \
  OR ($3::text IS NOT NULL AND m.ical_uid = $3 AND m.original_start IS NOT DISTINCT FROM $4) \
  OR ($5::text IS NOT NULL AND m.conference_key = $5 AND $6::timestamptz IS NOT NULL \
      AND m.scheduled_start IS NOT NULL AND m.scheduled_end IS NOT NULL AND ( \
        abs(extract(epoch FROM (m.scheduled_start - $6::timestamptz))) <= 900 \
        OR extract(epoch FROM (least(m.scheduled_end, $7::timestamptz) - greatest(m.scheduled_start, $6::timestamptz))) \
           >= 0.5 * least(extract(epoch FROM (m.scheduled_end - m.scheduled_start)), \
                          extract(epoch FROM ($7::timestamptz - $6::timestamptz))))) \
) ORDER BY m.created_at, m.number";

async fn candidates(tx: &mut Tx, row: &CalRow) -> Result<Vec<(Uuid, Timestamp, i64)>, Failure> {
    Ok(sqlx::query_as(CANDIDATES)
        .bind(row.id)
        .bind(&row.event_id)
        .bind(&row.ical_uid)
        .bind(row.original_start)
        .bind(&row.conference_key)
        .bind(row.starts_at)
        .bind(row.ends_at)
        .fetch_all(&mut **tx)
        .await?)
}

/// The job body of `meetings.calendar_event`, public for tests that race two resolutions.
///
/// # Errors
/// A retryable [`JobError`] when the store fails (a deadlock victim included).
pub async fn resolve_event_now(
    deps: &MeetingsDeps,
    cx: &Ctx,
    owner: Uuid,
    event_id: &str,
) -> Result<(), JobError> {
    if ensure_enabled(&deps.settings, cx.principal()).is_err() {
        return Ok(());
    }
    resolve_event(deps, cx, owner, event_id)
        .await
        .map_err(|e| e.job_error())
}

#[allow(clippy::too_many_lines)]
async fn resolve_event(
    deps: &MeetingsDeps,
    cx: &Ctx,
    owner: Uuid,
    event_id: &str,
) -> Result<(), Failure> {
    // The presence lookup takes its own connection: read it before this transaction holds one.
    let connected = deps.presence.connected_users().await?;
    // The project of a meeting this event may start: its owner's (plan decision 2). Also a lookup
    // on its own connections, so before the transaction.
    let project = MeetingProjects::new(deps)
        .for_owner(cx, Some(UserId::from_uuid(owner)))
        .await?;
    // So does the Zoom lookup, and it is only made for a Zoom copy whose host is not known yet.
    let ask_zoom = super::zoom_host::wants_check(deps, cx, owner, event_id).await?
        && super::zoom_host::configured(deps).await;
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    let Some(first) = cache::load(&mut tx, owner, event_id).await? else {
        tx.rollback().await?;
        return Ok(());
    };
    // Every identity key this event reads or writes, in sorted order (plan D4 "Locking").
    let mut keys = vec![format!("event:{}", first.event_id)];
    if let Some(u) = &first.ical_uid {
        keys.push(format!(
            "ical:{u}|{}",
            first
                .original_start
                .map_or(String::new(), |t| t.as_jiff().to_string())
        ));
    }
    if let Some(c) = &first.conference_key {
        keys.push(format!("conf:{c}"));
    }
    meeting::lock_keys(&mut tx, keys.clone()).await?;
    let Some(row) = cache::load(&mut tx, owner, event_id).await? else {
        tx.rollback().await?;
        return Ok(());
    };

    if ask_zoom && let Some(key) = &row.conference_key {
        super::zoom_host::enqueue(deps, &mut tx, key).await?;
    }

    // A recurring master is a series, not a meeting (plan G6 3).
    if row.is_master {
        super::series::on_master(deps, &mut tx, &row).await?;
        tx.commit().await?;
        return Ok(());
    }

    let mut found = candidates(&mut tx, &row).await?;
    // Meetings found through other keys: take their event locks too, then look again.
    if found.len() > 1 || !found.is_empty() {
        let mut extra: Vec<String> = Vec::new();
        for (id, _, _) in &found {
            let src: Option<String> =
                sqlx::query_scalar("SELECT source_event_id FROM meetings.meeting WHERE id = $1")
                    .bind(id)
                    .fetch_one(&mut *tx)
                    .await?;
            if let Some(s) = src {
                let key = format!("event:{s}");
                if !keys.contains(&key) {
                    extra.push(key);
                }
            }
        }
        if !extra.is_empty() {
            meeting::lock_keys(&mut tx, extra).await?;
            found = candidates(&mut tx, &row).await?;
        }
    }

    // A deleted meeting stays a tombstone: the same event never starts it again (CC3 D10).
    if !found.is_empty() {
        let ids: Vec<Uuid> = found.iter().map(|f| f.0).collect();
        let deleted: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM meetings.meeting WHERE id = ANY($1) AND deleted_at IS NOT NULL)",
        )
        .bind(&ids)
        .fetch_one(&mut *tx)
        .await?;
        if deleted {
            tx.commit().await?;
            return Ok(());
        }
    }

    let mut how = How::default();
    let id = if let Some((canonical, _, _)) = found.first().copied() {
        // Meetings of different projects are never merged (PJ4 decision 10, narrowing the
        // one-record-per-occurrence rule of ADR-0046/0047 for cross-project duplicates): the
        // event attaches to the oldest, whose project stays, and the others stay as they are.
        let projects: std::collections::HashMap<Uuid, Uuid> =
            sqlx::query_as("SELECT id, project_id FROM meetings.meeting WHERE id = ANY($1)")
                .bind(found.iter().map(|f| f.0).collect::<Vec<_>>())
                .fetch_all(&mut *tx)
                .await?
                .into_iter()
                .collect();
        for (other, _, _) in found.iter().skip(1) {
            if projects.get(other) != projects.get(&canonical) {
                tracing::info!(
                    meeting = %canonical,
                    other = %other,
                    "calendar match across projects: the meetings stay separate"
                );
                continue;
            }
            how.merged = true;
            how.primary_changed |= merge::merge_into(deps, &mut tx, cx, canonical, *other).await?;
        }
        canonical
    } else {
        // Nothing known: only a live event with a conference and times starts a meeting.
        if row.cancelled()
            || row.minimized
            || row.conference_key.is_none()
            || row.starts_at.is_none()
        {
            tx.commit().await?;
            return Ok(());
        }
        let acl = meeting_acl(&AclInput {
            has_content: false,
            has_media: false,
            classified: true,
            private: false,
            participants: Vec::new(),
            owner: None,
        });
        let (id, _) = create_meeting(
            &deps.graph,
            &mut tx,
            cx,
            NewMeeting {
                title: row
                    .title
                    .clone()
                    .filter(|t| !t.trim().is_empty())
                    .map_or_else(
                        || "Meeting".to_owned(),
                        |t| t.trim().chars().take(255).collect(),
                    ),
                created_from: CreatedFrom::Calendar,
                source_event_id: Some(row.event_id.clone()),
                acl,
                project_id: Some(project),
            },
        )
        .await?;
        how.created = true;
        id.as_uuid()
    };
    sqlx::query(
        "INSERT INTO meetings.calendar_event_link (calendar_event_id, meeting_id) VALUES ($1, $2) \
         ON CONFLICT (calendar_event_id) DO UPDATE SET meeting_id = EXCLUDED.meeting_id",
    )
    .bind(row.id)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    let after = apply(deps, &mut tx, cx, id, how, &connected).await?;
    tx.commit().await?;
    if after.purged {
        crate::purge::settle_tasks(deps, id).await;
    }
    Ok(())
}
