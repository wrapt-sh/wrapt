//! Importing one Granola note (plan D3, D3a, D4 to D8, D10, D11): one transaction per note.
//! Identity first (the note's capture, then its calendar event), participants, rules, speakers,
//! segments, summary, primary capture, ACL, events and the `meetings.process` start.

use std::collections::HashMap;
use std::time::Duration;

use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_integrations_api::IntegrationsError;
use wrapt_integrations_api::granola::{GranolaNote, GranolaNoteRead};
use wrapt_jobs::{JobDraft, JobError};
use wrapt_meetings_api::events::{
    CAPTURE_FAILED, CAPTURE_IMPORTED, CaptureFailedV1, CaptureImportedV1, MEETING_HELD,
    MEETING_RECORDING_SKIPPED, MEETING_TRANSCRIBED, MeetingHeldV1, MeetingRecordingSkippedV2,
    MeetingTranscribedV1,
};
use wrapt_meetings_api::{DecisionReason, HeldEvidence, MeetingCategory, RecordDecision};

use crate::SCHEMA;
use crate::acl::{AclInput, meeting_acl};
use crate::deps::MeetingsDeps;
use crate::events::{Facts, emit};
use crate::failure::Failure;
use crate::meeting::{self, MeetingRow, effective_private};
use crate::people::{self, ParticipantRole, Person, Response, is_internal_email, is_room_address};
use crate::projects::MeetingProjects;
use crate::repo::{CreatedFrom, NewMeeting, create_meeting};
use crate::rules::{self, CalendarFacts, ManualDecision, OptOutAction, RuleInputs, RuleSettings};
use crate::segments::{self, RawLine};
use crate::settings::{
    IMPORT_HOSTED_BY_OTHERS, KEYWORDS, OPT_OUT_ACTION, OPT_OUT_MARKERS, ensure_enabled,
};
use crate::speakers::{self, Attribution, Candidate, Who};

/// How long a pending classification waits for the calendar (plan D3a).
const CLASSIFY_BOUND: Duration = Duration::from_secs(60 * 60);
/// How often the classify job looks again.
pub(crate) const CLASSIFY_EVERY: Duration = Duration::from_secs(10 * 60);
/// How long a provider outage delays an import before the next try.
const OUTAGE_SNOOZE: Duration = Duration::from_secs(5 * 60);

/// Granola's `updated_at` in milliseconds: the version of a note.
pub(crate) fn version_of(updated_at: Timestamp) -> i64 {
    updated_at.as_jiff().as_millisecond()
}

/// The job body of `meetings.import_note`: skips what is already imported, then imports.
pub(crate) async fn run_import_job(
    deps: &MeetingsDeps,
    cx: &Ctx,
    note_id: &str,
    version: i64,
) -> Result<(), JobError> {
    if ensure_enabled(&deps.settings, cx.principal()).is_err() {
        return Ok(());
    }
    let imported = imported_version(deps, cx, note_id)
        .await
        .map_err(|e| e.job_error())?;
    if imported.is_some_and(|i| i >= version) {
        return Ok(());
    }
    import_note_now(deps, cx, note_id, version).await
}

async fn imported_version(
    deps: &MeetingsDeps,
    cx: &Ctx,
    note_id: &str,
) -> Result<Option<i64>, Failure> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    let v: Option<Option<i64>> =
        sqlx::query_scalar("SELECT imported_version FROM meetings.note_sync WHERE note_id = $1")
            .bind(note_id.to_lowercase())
            .fetch_optional(&mut *tx)
            .await?;
    tx.rollback().await?;
    Ok(v.flatten())
}

/// Reads the note and imports it (or records what the provider said), whatever was imported
/// before. At-least-once safe: a repeat finds the capture first and changes nothing when the
/// content is the same.
///
/// # Errors
/// A [`JobError`]: snooze for a provider outage, retryable for an unexpected failure, permanent
/// when the provider refuses and there is no capture to mark.
pub async fn import_note_now(
    deps: &MeetingsDeps,
    cx: &Ctx,
    note_id: &str,
    version: i64,
) -> Result<(), JobError> {
    if ensure_enabled(&deps.settings, cx.principal()).is_err() {
        return Ok(());
    }
    match deps.granola.note(cx, note_id).await {
        Ok(GranolaNoteRead::Found(note)) => import_found(deps, cx, &note, version)
            .await
            .map_err(|e| e.job_error()),
        Ok(GranolaNoteRead::NotConfigured) => {
            tracing::debug!("Granola is not configured; the note is not imported");
            Ok(())
        }
        Ok(GranolaNoteRead::NotFound) => mark_removed(deps, cx, note_id, version)
            .await
            .map_err(|e| e.job_error()),
        Err(IntegrationsError::ProviderUnavailable | IntegrationsError::Unavailable) => {
            Err(JobError::snooze(OUTAGE_SNOOZE))
        }
        Err(IntegrationsError::Internal) => Err(JobError::retryable("Granola read failed")),
        Err(other) => mark_failed(deps, cx, note_id, other.code())
            .await
            .map_err(|e| e.job_error())?,
    }
}

// ---- failure and removal ------------------------------------------------------------------

async fn capture_of(tx: &mut Tx, note_id: &str) -> Result<Option<(Uuid, Uuid, String)>, Failure> {
    Ok(sqlx::query_as(
        "SELECT id, meeting_id, status FROM meetings.capture \
         WHERE provider = 'granola' AND provider_ref = $1",
    )
    .bind(note_id.to_lowercase())
    .fetch_optional(&mut **tx)
    .await?)
}

async fn set_capture_status(
    tx: &mut Tx,
    cx: &Ctx,
    capture: Uuid,
    status: &str,
    reason: Option<&str>,
) -> Result<(), Failure> {
    sqlx::query(
        "UPDATE meetings.capture SET \
           content_kept = ($2 IN ('removed', 'failed') AND (status = 'imported' OR content_kept)), \
           status = $2, failure_reason = $3, updated_at = $4 WHERE id = $1",
    )
    .bind(capture)
    .bind(status)
    .bind(reason)
    .bind(cx.now())
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "INSERT INTO meetings.capture_event (id, capture_id, status, reason, at) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(Uuid::now_v7())
    .bind(capture)
    .bind(status)
    .bind(reason)
    .bind(cx.now())
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The provider refused for good. With a capture, it is marked `failed` and the owner is told;
/// without one there is no meeting to attach the failure to, so the job is discarded.
async fn mark_failed(
    deps: &MeetingsDeps,
    cx: &Ctx,
    note_id: &str,
    code: &'static str,
) -> Result<Result<(), JobError>, Failure> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    meeting::lock_keys(&mut tx, vec![capture_key(note_id)]).await?;
    let Some((capture, meeting_id, _)) = capture_of(&mut tx, note_id).await? else {
        tx.rollback().await?;
        return Ok(Err(JobError::permanent(
            "provider_rejected",
            "Granola refused the note and no capture exists",
        )));
    };
    set_capture_status(&mut tx, cx, capture, "failed", Some(code)).await?;
    let row = meeting::refresh_acl(deps, &mut tx, meeting_id).await?;
    meeting::announce_primary(deps, &mut tx, meeting_id).await?;
    let facts = meeting::facts(&mut tx, meeting_id).await?;
    emit(
        deps,
        &mut tx,
        &facts,
        CAPTURE_FAILED,
        &CaptureFailedV1 {
            meeting_id,
            meeting: row.key(),
            capture_id: capture,
            note_id: note_id.to_lowercase(),
            reason: code.to_owned(),
            owner_id: facts.owner,
            visibility: facts.privacy,
            title: facts.event_title(),
            stage: None,
            recipients: Vec::new(),
            source: None,
        },
    )
    .await?;
    tx.commit().await?;
    Ok(Ok(()))
}

/// The note is gone from Granola: an existing capture becomes `removed`; nothing is deleted.
async fn mark_removed(
    deps: &MeetingsDeps,
    cx: &Ctx,
    note_id: &str,
    version: i64,
) -> Result<(), Failure> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    meeting::lock_keys(&mut tx, vec![capture_key(note_id)]).await?;
    if let Some((capture, meeting_id, status)) = capture_of(&mut tx, note_id).await? {
        if status != "removed" {
            set_capture_status(&mut tx, cx, capture, "removed", None).await?;
            meeting::refresh_acl(deps, &mut tx, meeting_id).await?;
            meeting::announce_primary(deps, &mut tx, meeting_id).await?;
        }
        record_imported_version(&mut tx, cx, note_id, version).await?;
    }
    tx.commit().await?;
    Ok(())
}

pub(crate) fn capture_key(note_id: &str) -> String {
    format!("capture:granola:{}", note_id.to_lowercase())
}

async fn record_imported_version(
    tx: &mut Tx,
    cx: &Ctx,
    note_id: &str,
    version: i64,
) -> Result<(), Failure> {
    sqlx::query(
        "INSERT INTO meetings.note_sync (note_id, seen_version, imported_version, updated_at) \
         VALUES ($1, $2, $2, $3) \
         ON CONFLICT (note_id) DO UPDATE SET \
           seen_version = GREATEST(meetings.note_sync.seen_version, EXCLUDED.seen_version), \
           imported_version = GREATEST(COALESCE(meetings.note_sync.imported_version, 0), EXCLUDED.imported_version), \
           updated_at = EXCLUDED.updated_at",
    )
    .bind(note_id.to_lowercase())
    .bind(version)
    .bind(cx.now())
    .execute(&mut **tx)
    .await?;
    Ok(())
}

// ---- people --------------------------------------------------------------------------------

pub(crate) struct Slot {
    pub(crate) id: Uuid,
    pub(crate) person: Person,
    pub(crate) attended: bool,
    pub(crate) exists: bool,
    /// "External participant #n": n, for a person who is pseudonymised or tombstoned.
    pub(crate) external_n: Option<i32>,
    /// The salted hash of a tombstoned person's address, so a later import finds the same slot.
    pub(crate) external_key: Option<String>,
}

/// The hash that stands for a tombstoned address in a participant row (CC3 D9): the address is
/// never stored.
pub(crate) fn external_key(email: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(format!(
        "meetings:participant:{}",
        email.trim().to_lowercase()
    ));
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// What a participant row holds, in a form that compares as a set (plan D16: a change of people
/// re-indexes the meeting).
pub(crate) fn people_fingerprint(slots: &[Slot]) -> Vec<String> {
    let mut out: Vec<String> = slots
        .iter()
        .map(|s| {
            let p = &s.person;
            format!(
                "{:?}|{}|{:?}|{}|{}|{}|{}",
                p.email,
                p.display_name,
                p.user_id,
                p.internal,
                role_str(p.role),
                response_str(p.response),
                s.attended
            )
        })
        .collect();
    out.sort_unstable();
    out
}

pub(crate) struct Incoming<'a> {
    pub(crate) email: &'a str,
    pub(crate) name: &'a str,
    pub(crate) role: ParticipantRole,
    pub(crate) attended: bool,
}

fn rank(role: ParticipantRole) -> u8 {
    match role {
        ParticipantRole::Organiser => 3,
        ParticipantRole::Invitee => 2,
        ParticipantRole::Attendee => 1,
    }
}

pub(crate) fn role_str(role: ParticipantRole) -> &'static str {
    match role {
        ParticipantRole::Organiser => "organiser",
        ParticipantRole::Invitee => "invitee",
        ParticipantRole::Attendee => "attendee",
    }
}

fn parse_role(s: &str) -> ParticipantRole {
    match s {
        "organiser" => ParticipantRole::Organiser,
        "invitee" => ParticipantRole::Invitee,
        _ => ParticipantRole::Attendee,
    }
}

pub(crate) fn response_str(r: Response) -> &'static str {
    match r {
        Response::Accepted => "accepted",
        Response::Declined => "declined",
        Response::Tentative => "tentative",
        Response::NeedsAction => "needs_action",
        Response::Unknown => "unknown",
    }
}

fn parse_response(s: &str) -> Response {
    match s {
        "accepted" => Response::Accepted,
        "declined" => Response::Declined,
        "tentative" => Response::Tentative,
        "needs_action" => Response::NeedsAction,
        _ => Response::Unknown,
    }
}

pub(crate) struct Directory {
    pub(crate) domains: Vec<String>,
    pub(crate) users: HashMap<String, UserId>,
    pub(crate) names: HashMap<UserId, String>,
    /// Addresses an erasure request has tombstoned (ADR-0019): stored as "External participant
    /// #n", never with the address.
    pub(crate) tombstoned: std::collections::HashSet<String>,
}

/// A tombstoned person: one slot per person, named "External participant #n".
fn merge_tombstoned(slots: &mut Vec<Slot>, incoming: &Incoming<'_>, email: &str) {
    let key = external_key(email);
    if let Some(slot) = slots
        .iter_mut()
        .find(|s| s.external_key.as_deref() == Some(key.as_str()))
    {
        if rank(incoming.role) > rank(slot.person.role) {
            slot.person.role = incoming.role;
        }
        slot.attended |= incoming.attended;
        return;
    }
    let n = slots.iter().filter_map(|s| s.external_n).max().unwrap_or(0) + 1;
    let order = slots.len();
    slots.push(Slot {
        id: Uuid::now_v7(),
        person: Person {
            email: None,
            display_name: crate::privacy::external_label(n),
            user_id: None,
            internal: false,
            is_room: false,
            role: incoming.role,
            response: Response::Unknown,
            invite_order: order,
        },
        attended: incoming.attended,
        exists: false,
        external_n: Some(n),
        external_key: Some(key),
    });
}

pub(crate) fn merge_in(slots: &mut Vec<Slot>, dir: &Directory, incoming: &Incoming<'_>) {
    let email = incoming.email.trim().to_lowercase();
    if email.is_empty() || !email.contains('@') {
        return;
    }
    if dir.tombstoned.contains(&email) {
        merge_tombstoned(slots, incoming, &email);
        return;
    }
    if let Some(slot) = slots
        .iter_mut()
        .find(|s| s.person.email.as_deref() == Some(email.as_str()))
    {
        if rank(incoming.role) > rank(slot.person.role) {
            slot.person.role = incoming.role;
        }
        slot.attended |= incoming.attended;
        if slot.person.display_name.is_empty() {
            slot.person.display_name = incoming.name.trim().to_owned();
        }
        return;
    }
    let user_id = dir.users.get(&email).copied();
    let display_name = user_id
        .and_then(|u| dir.names.get(&u).cloned())
        .unwrap_or_else(|| incoming.name.trim().to_owned());
    let order = slots.len();
    slots.push(Slot {
        id: Uuid::now_v7(),
        person: Person {
            internal: is_internal_email(&email, &dir.domains),
            is_room: is_room_address(Some(&email), false),
            email: Some(email),
            display_name,
            user_id,
            role: incoming.role,
            response: Response::Unknown,
            invite_order: order,
        },
        attended: incoming.attended,
        exists: false,
        external_n: None,
        external_key: None,
    });
}

pub(crate) async fn load_slots(tx: &mut Tx, meeting: Uuid) -> Result<Vec<Slot>, Failure> {
    use sqlx::Row;
    let rows = sqlx::query(
        "SELECT id, display_name, email, user_id, internal, role, response, attended, is_room, \
           external_n, external_key \
         FROM meetings.participant WHERE meeting_id = $1 ORDER BY id",
    )
    .bind(meeting)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .iter()
        .enumerate()
        .map(|(i, r)| Slot {
            id: r.get("id"),
            attended: r.get("attended"),
            exists: true,
            external_n: r.get("external_n"),
            external_key: r.get("external_key"),
            person: Person {
                email: r.get("email"),
                display_name: r.get("display_name"),
                user_id: r.get::<Option<Uuid>, _>("user_id").map(UserId::from_uuid),
                internal: r.get("internal"),
                is_room: r.get("is_room"),
                role: parse_role(&r.get::<String, _>("role")),
                response: parse_response(&r.get::<String, _>("response")),
                invite_order: i,
            },
        })
        .collect())
}

/// The workspace users behind `emails`, with their names, and the workspace domains.
pub(crate) async fn directory(
    deps: &MeetingsDeps,
    emails: &[String],
) -> Result<Directory, Failure> {
    let users = deps.identity.users_by_email(emails).await?;
    let mut names = HashMap::new();
    for id in users.values() {
        if let Some(u) = deps.identity.user(*id).await? {
            names.insert(*id, u.display_name);
        }
    }
    // Tombstones (ADR-0019): an erased person is never recreated by an import or the calendar.
    let system = Ctx::system("meetings.import", deps.clock.clone());
    let mut tombstoned = std::collections::HashSet::new();
    let mut seen = std::collections::HashSet::new();
    for email in emails {
        let email = email.trim().to_lowercase();
        if email.is_empty() || !seen.insert(email.clone()) {
            continue;
        }
        let gone = deps
            .privacy
            .is_tombstoned(&system, wrapt_privacy_api::IdentifierKind::Email, &email)
            .await
            .map_err(|_| Failure::Invalid("the tombstones could not be read"))?;
        if gone {
            tombstoned.insert(email);
        }
    }
    Ok(Directory {
        domains: deps.identity.config().workspace_domains.clone(),
        users,
        names,
        tombstoned,
    })
}

/// Upserts the participant rows of `slots`: people with an address by email, a name from a
/// speaker once.
pub(crate) async fn persist_slots(
    tx: &mut Tx,
    meeting: Uuid,
    slots: &[Slot],
) -> Result<(), Failure> {
    for slot in slots {
        let p = &slot.person;
        if p.email.is_none() && slot.exists {
            continue;
        }
        let sql = if p.email.is_some() {
            "INSERT INTO meetings.participant \
               (id, meeting_id, display_name, email, user_id, internal, role, response, attended, is_room, \
                external_n, external_key) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12) \
             ON CONFLICT (meeting_id, email) WHERE email IS NOT NULL DO UPDATE SET \
               display_name = EXCLUDED.display_name, user_id = EXCLUDED.user_id, \
               internal = EXCLUDED.internal, role = EXCLUDED.role, response = EXCLUDED.response, \
               attended = EXCLUDED.attended"
        } else {
            "INSERT INTO meetings.participant \
               (id, meeting_id, display_name, email, user_id, internal, role, response, attended, is_room, \
                external_n, external_key) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)"
        };
        sqlx::query(sql)
            .bind(slot.id)
            .bind(meeting)
            .bind(&p.display_name)
            .bind(&p.email)
            .bind(p.user_id.map(|u| u.as_uuid()))
            .bind(p.internal)
            .bind(role_str(p.role))
            .bind(response_str(p.response))
            .bind(slot.attended)
            .bind(p.is_room)
            .bind(slot.external_n)
            .bind(&slot.external_key)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

pub(crate) async fn staff(deps: &MeetingsDeps) -> Result<Vec<UserId>, Failure> {
    let cx = Ctx::system("meetings.import", deps.clock.clone());
    let mut out = Vec::new();
    let mut after = None;
    loop {
        let page = deps.identity.list_users(&cx, after, 200).await?;
        out.extend(
            page.users
                .iter()
                .filter(|u| {
                    u.status == wrapt_identity::UserStatus::Active
                        && !u.is_system
                        && u.role != wrapt_core::principal::Role::Guest
                })
                .map(|u| u.id),
        );
        match page.next {
            Some(next) => after = Some(next),
            None => return Ok(out),
        }
    }
}

// ---- the import ----------------------------------------------------------------------------

struct ResolvedLine {
    attr: Attribution,
    label: String,
    slot: Option<usize>,
}

fn title_of(note: &GranolaNote) -> String {
    let event = note
        .calendar_event
        .as_ref()
        .and_then(|e| e.event_title.as_deref());
    let title = note
        .title
        .as_deref()
        .filter(|t| !t.trim().is_empty())
        .or(event.filter(|t| !t.trim().is_empty()))
        .unwrap_or("Untitled meeting");
    title.trim().chars().take(255).collect()
}

#[allow(clippy::too_many_lines)]
async fn import_found(
    deps: &MeetingsDeps,
    cx: &Ctx,
    note: &GranolaNote,
    version: i64,
) -> Result<(), Failure> {
    let now = cx.now();
    let note_key = note.id.to_lowercase();
    let calendar = note.calendar_event.as_ref();
    let event_id = calendar
        .and_then(|e| e.calendar_event_id.as_deref())
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .map(str::to_owned);

    // Identity lookups happen before the transaction (they use their own).
    let mut emails: Vec<String> = vec![note.owner.email.clone()];
    emails.extend(note.attendees.iter().map(|a| a.email.clone()));
    if let Some(c) = calendar {
        emails.extend(c.invitees.iter().cloned());
        emails.extend(c.organiser.iter().cloned());
    }
    let dir = directory(deps, &emails).await?;
    let staff = staff(deps).await?;
    let rule_settings = RuleSettings {
        opt_out_markers: deps.settings.get(&OPT_OUT_MARKERS).0,
        opt_out_action: OptOutAction::from_setting(&deps.settings.get(&OPT_OUT_ACTION)),
        import_hosted_by_others: deps.settings.get(&IMPORT_HOSTED_BY_OTHERS),
        keywords: deps.settings.get(&KEYWORDS).0,
    };

    // The presence lookup takes its own connection: read it before this transaction holds one.
    let connected = deps.presence.connected_users().await?;
    // The project of a meeting this note may start: its note-taker's, found through the user
    // directory (plan decision 2). Its own lookups, so before the transaction.
    let project = MeetingProjects::new(deps)
        .for_owner(
            cx,
            dir.users
                .get(&note.owner.email.trim().to_lowercase())
                .copied(),
        )
        .await?;

    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    let mut keys = vec![capture_key(&note.id)];
    if let Some(e) = &event_id {
        keys.push(format!("event:{e}"));
    }
    meeting::lock_keys(&mut tx, keys).await?;

    // Identity (plan D4): the note's own capture first, then its calendar event.
    let existing_capture: Option<(Uuid, Uuid, String)> = capture_of(&mut tx, &note.id).await?;
    let mut meeting_id: Option<Uuid> = existing_capture.as_ref().map(|c| c.1);
    if meeting_id.is_none()
        && let Some(e) = &event_id
    {
        meeting_id = sqlx::query_scalar(
            "SELECT l.meeting_id FROM meetings.calendar_event_link l \
             JOIN meetings.calendar_event ce ON ce.id = l.calendar_event_id \
             WHERE ce.event_id = $1 ORDER BY l.meeting_id LIMIT 1",
        )
        .bind(e)
        .fetch_optional(&mut *tx)
        .await?;
        if meeting_id.is_none() {
            meeting_id = sqlx::query_scalar(
                "SELECT id FROM meetings.meeting WHERE source_event_id = $1 AND merged_into IS NULL",
            )
            .bind(e)
            .fetch_optional(&mut *tx)
            .await?;
        }
    }
    // A merged meeting answers through the one it was merged into.
    for _ in 0..5 {
        let Some(id) = meeting_id else { break };
        let merged: Option<Uuid> =
            sqlx::query_scalar("SELECT merged_into FROM meetings.meeting WHERE id = $1")
                .bind(id)
                .fetch_one(&mut *tx)
                .await?;
        match merged {
            Some(target) => meeting_id = Some(target),
            None => break,
        }
    }
    let existing: Option<MeetingRow> = match meeting_id {
        Some(id) => Some(meeting::load(&mut tx, id, true).await?),
        None => None,
    };
    // Retention purged this meeting, or a person deleted it: what it kept is a tombstone, and a
    // later change of the note does not bring the content back (plan D19, CC3 D10).
    if existing
        .as_ref()
        .is_some_and(|m| m.purged_at.is_some() || m.deleted_at.is_some())
    {
        tx.rollback().await?;
        return Ok(());
    }
    // An erasure request touched this note's meeting: a later version is withheld before anything
    // is persisted, so the erased names and text cannot come back (CC3 D9). The
    // version is recorded without content.
    if let Some((capture, _, _)) = &existing_capture {
        let locked: bool = sqlx::query_scalar(
            "SELECT erasure_locked_at IS NOT NULL FROM meetings.capture WHERE id = $1",
        )
        .bind(capture)
        .fetch_one(&mut *tx)
        .await?;
        if locked {
            sqlx::query(
                "INSERT INTO meetings.capture_event (id, capture_id, status, reason, at) \
                 VALUES ($1, $2, 'withheld_after_erasure', NULL, $3)",
            )
            .bind(Uuid::now_v7())
            .bind(capture)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            record_imported_version(&mut tx, cx, &note_key, version).await?;
            tx.commit().await?;
            return Ok(());
        }
    }

    // Whether the meeting already shows imported content, before this note changes anything.
    let had_content = match &existing {
        Some(m) => meeting::has_content(&mut tx, m.id).await?,
        None => false,
    };

    // Participants: what is stored, then the note (plan D8).
    let mut slots = match &existing {
        Some(m) => load_slots(&mut tx, m.id).await?,
        None => Vec::new(),
    };
    let people_before = people_fingerprint(&slots);
    let owner_email = note.owner.email.trim().to_lowercase();
    if let Some(c) = calendar {
        if let Some(o) = &c.organiser {
            merge_in(
                &mut slots,
                &dir,
                &Incoming {
                    email: o,
                    name: "",
                    role: ParticipantRole::Organiser,
                    attended: false,
                },
            );
        }
        for invitee in &c.invitees {
            merge_in(
                &mut slots,
                &dir,
                &Incoming {
                    email: invitee,
                    name: "",
                    role: ParticipantRole::Invitee,
                    attended: false,
                },
            );
        }
    }
    for a in &note.attendees {
        merge_in(
            &mut slots,
            &dir,
            &Incoming {
                email: &a.email,
                name: a.name.as_deref().unwrap_or(""),
                role: ParticipantRole::Attendee,
                attended: true,
            },
        );
    }
    merge_in(
        &mut slots,
        &dir,
        &Incoming {
            email: &owner_email,
            name: note.owner.name.as_deref().unwrap_or(""),
            role: ParticipantRole::Attendee,
            attended: true,
        },
    );

    // Speakers (plan D7) and the lines in order.
    let mut lines: Vec<&wrapt_integrations_api::granola::GranolaTranscriptLine> = note
        .transcript
        .iter()
        .filter(|l| !l.text.trim().is_empty())
        .collect();
    lines.sort_by_key(|l| l.start_time);
    let candidates: Vec<Candidate> = slots
        .iter()
        .map(|s| Candidate {
            display_name: s.person.display_name.clone(),
            is_user: s.person.user_id.is_some(),
        })
        .collect();
    let owner_key = external_key(&owner_email);
    let owner_slot = slots.iter().position(|s| {
        s.person.email.as_deref() == Some(owner_email.as_str())
            || s.external_key.as_deref() == Some(owner_key.as_str())
    });
    // Tombstoned attendees are named in the note; a transcript line under that name belongs to
    // their "External participant #n" slot, not to a new name-only person.
    let mut tombstoned_names: HashMap<String, usize> = HashMap::new();
    for a in &note.attendees {
        let email = a.email.trim().to_lowercase();
        if let (true, Some(name)) = (dir.tombstoned.contains(&email), a.name.as_deref()) {
            let key = external_key(&email);
            if let Some(i) = slots
                .iter()
                .position(|s| s.external_key.as_deref() == Some(key.as_str()))
            {
                tombstoned_names.insert(people::normalise_name(name), i);
            }
        }
    }
    if dir.tombstoned.contains(&owner_email)
        && let (Some(name), Some(i)) = (note.owner.name.as_deref(), owner_slot)
    {
        tombstoned_names.insert(people::normalise_name(name), i);
    }
    let mut resolved: Vec<ResolvedLine> = Vec::with_capacity(lines.len());
    for line in &lines {
        let attr = speakers::attribute(&line.speaker, &candidates);
        let (label, slot) = match &attr.who {
            Who::NoteOwner => (
                owner_slot
                    .map(|i| slots[i].person.display_name.clone())
                    .filter(|n| !n.is_empty())
                    .or_else(|| note.owner.name.clone().filter(|n| !n.trim().is_empty()))
                    .unwrap_or_else(|| owner_email.split('@').next().unwrap_or("Me").to_owned()),
                owner_slot,
            ),
            Who::Participant(i) => (slots[*i].person.display_name.clone(), Some(*i)),
            Who::Text(name) if tombstoned_names.contains_key(&people::normalise_name(name)) => {
                let i = tombstoned_names[&people::normalise_name(name)];
                (slots[i].person.display_name.clone(), Some(i))
            }
            Who::Text(name) => {
                let wanted = people::normalise_name(name);
                let at = slots.iter().position(|s| {
                    s.person.email.is_none()
                        && people::normalise_name(&s.person.display_name) == wanted
                });
                let at = at.unwrap_or_else(|| {
                    let order = slots.len();
                    slots.push(Slot {
                        id: Uuid::now_v7(),
                        person: Person {
                            email: None,
                            display_name: name.clone(),
                            user_id: None,
                            internal: false,
                            is_room: false,
                            role: ParticipantRole::Attendee,
                            response: Response::Unknown,
                            invite_order: order,
                        },
                        attended: true,
                        exists: false,
                        external_n: None,
                        external_key: None,
                    });
                    order
                });
                (name.clone(), Some(at))
            }
            Who::Label(l) => (l.clone(), None),
            Who::Other => ("Other participant".to_owned(), None),
        };
        resolved.push(ResolvedLine { attr, label, slot });
    }
    let raw: Vec<RawLine> = lines
        .iter()
        .zip(&resolved)
        .map(|(l, r)| RawLine {
            start: l.start_time,
            end: l.end_time,
            speaker: r.label.clone(),
            text: l.text.clone(),
        })
        .collect();
    let segs = segments::relative_segments(&raw);
    debug_assert_eq!(segs.len(), resolved.len());
    let hash = segments::content_hash(&segs);
    let first_start = lines.first().map(|l| l.start_time);
    let last_end = lines.iter().map(|l| l.end_time).max();

    let participants_changed = existing.is_some() && people_fingerprint(&slots) != people_before;

    // Kind, category, owner (plan D8): people with an address only.
    let persons: Vec<Person> = slots
        .iter()
        .filter(|s| s.person.email.is_some())
        .map(|s| s.person.clone())
        .collect();
    let kind = people::meeting_kind(&persons);
    let manual_category = existing
        .as_ref()
        .filter(|m| m.category_manual)
        .and_then(|m| MeetingCategory::parse(&m.category));
    let category = people::category(kind, &persons, &staff, manual_category);
    // An external meeting keeps the category CRM matching gave it.
    let category = match &existing {
        Some(m) => people::keep_crm_category(kind, &m.category, category),
        None => category,
    };
    // The note-taker of the earliest created note stands in for "the primary note's owner".
    let this_owner = dir.users.get(&owner_email).copied();
    let earlier: Option<(Option<Uuid>, Timestamp)> =
        match &existing {
            Some(m) => sqlx::query_as(
                "SELECT owner_user_id, COALESCE(note_created_at, created_at) FROM meetings.capture \
             WHERE meeting_id = $1 AND provider_ref <> $2 AND status = 'imported' \
             ORDER BY COALESCE(note_created_at, created_at), id LIMIT 1",
            )
            .bind(m.id)
            .bind(&note_key)
            .fetch_optional(&mut *tx)
            .await?,
            None => None,
        };
    let note_owner = match earlier {
        Some((owner, at)) if at <= note.created_at => owner.map(UserId::from_uuid),
        _ => this_owner,
    };
    let owner = people::meeting_owner(&persons, note_owner).map(|u| u.as_uuid());
    let organiser_email = calendar
        .and_then(|c| c.organiser.as_deref())
        .map(|o| o.trim().to_lowercase())
        .filter(|o| !o.is_empty());
    let hosted_by_us = organiser_email.as_deref().map_or_else(
        || existing.as_ref().is_none_or(|m| m.hosted_by_us),
        |o| is_internal_email(o, &dir.domains),
    );
    // A Zoom meeting is ours when our Zoom account has it (plan D7), once Zoom has said so.
    let hosted_by_us = crate::calendar::zoom_host_known(
        &mut tx,
        existing.as_ref().and_then(|m| m.conference_key.as_deref()),
        event_id.as_deref(),
    )
    .await?
    .unwrap_or(hosted_by_us);

    // Rules (plan D6). The calendar's visibility and responses arrive with G6.
    let manual = existing.as_ref().and_then(|m| {
        match (m.record_decision.as_str(), m.decision_reason.as_deref()) {
            ("skip", Some("manual_skip")) => Some(ManualDecision::ManualSkip),
            ("skip", Some("objection")) => Some(ManualDecision::Objection),
            _ => None,
        }
    });
    let manual_held = manual.is_some();
    let linked = crate::calendar::resolve::linked_flags(
        &mut tx,
        existing.as_ref().map(|m| m.id),
        event_id.as_deref(),
    )
    .await?;
    let decision = rules::decide(&RuleInputs {
        manual,
        title: Some(note.title.clone().unwrap_or_default()),
        description: calendar.and_then(|c| c.event_title.clone()),
        humans_internal: persons
            .iter()
            .filter(|p| !p.is_room)
            .map(|p| p.internal)
            .collect(),
        hosted_by_us,
        calendar: linked.map(|(private, opt_out_marker)| CalendarFacts {
            private,
            opt_out_marker,
            invitees: crate::calendar::resolve::invitees_of(&persons),
        }),
        series: match &existing {
            Some(m) => crate::series::rules_of(&mut tx, m.id).await?,
            None => rules::SeriesRules::default(),
        },
        settings: rule_settings,
    });
    let skipped = decision.decision == RecordDecision::Skip;
    let (privacy, privacy_manual) = existing
        .as_ref()
        .map_or(("standard".to_owned(), false), |m| {
            (m.privacy.clone(), m.privacy_manual)
        });
    let private = effective_private(&privacy, privacy_manual, decision.decision.as_str());

    // Classification before exposure (plan D3a).
    let internal_users: Vec<UserId> = persons
        .iter()
        .filter(|p| p.internal)
        .filter_map(|p| p.user_id)
        .collect();
    let first_capture_at: Option<Timestamp> = match &existing {
        Some(m) => {
            sqlx::query_scalar("SELECT min(created_at) FROM meetings.capture WHERE meeting_id = $1")
                .bind(m.id)
                .fetch_one(&mut *tx)
                .await?
        }
        None => None,
    };
    let classified = match (&event_id, &existing) {
        (None, _) => true,
        (Some(_), Some(m)) if m.classified() && first_capture_at.is_some() => true,
        (Some(e), _) => {
            deps.presence.event_cached(&mut tx, e).await?
                || !internal_users.iter().any(|u| connected.contains(u))
                || first_capture_at.is_some_and(|t| elapsed(t, now) >= CLASSIFY_BOUND)
        }
    };

    // The meeting row.
    let title = existing
        .as_ref()
        .map_or_else(|| title_of(note), |m| m.title.clone());
    let owner_user = owner.map(UserId::from_uuid);
    let has_media = match &existing {
        Some(m) => crate::recordings::has_media(&mut tx, m.id).await?,
        None => false,
    };
    let acl = meeting_acl(&AclInput {
        has_content: !skipped,
        has_media,
        classified,
        private,
        participants: internal_users.clone(),
        owner: owner_user,
    });
    let (id, number) = match &existing {
        Some(m) => (m.id, m.number),
        None => {
            let (id, key) = create_meeting(
                &deps.graph,
                &mut tx,
                cx,
                NewMeeting {
                    title: title.clone(),
                    created_from: CreatedFrom::Granola,
                    source_event_id: event_id.clone(),
                    acl: acl.clone(),
                    project_id: Some(project),
                },
            )
            .await?;
            (id.as_uuid(), i64::try_from(key.number()).unwrap_or(0))
        }
    };
    let cal_start = calendar.and_then(|c| c.scheduled_start);
    let cal_end = calendar.and_then(|c| c.scheduled_end);
    let prior = existing.as_ref();
    let actual_start = min_opt(prior.and_then(|m| m.actual_start), first_start);
    let actual_end = max_opt(prior.and_then(|m| m.actual_end), last_end);
    let (scheduled_start, scheduled_end) = if calendar.is_some() {
        (
            prior.and_then(|m| m.scheduled_start).or(cal_start),
            prior.and_then(|m| m.scheduled_end).or(cal_end),
        )
    } else {
        (
            min_opt(prior.and_then(|m| m.scheduled_start), first_start),
            max_opt(prior.and_then(|m| m.scheduled_end), last_end),
        )
    };
    let current_state = prior.map_or("none", |m| m.insights_state.as_str());
    let insights_state = if !classified {
        "awaiting_classification"
    } else if skipped {
        if current_state == "awaiting_classification" {
            "none"
        } else {
            current_state
        }
    } else if private {
        if current_state == "done" {
            "done"
        } else {
            "waiting_eu_route"
        }
    } else if matches!(
        current_state,
        "awaiting_classification" | "waiting_eu_route"
    ) {
        "none"
    } else {
        current_state
    };
    let status = if skipped {
        prior.map_or("awaiting_notes", |m| m.status.as_str())
    } else {
        "imported"
    };
    let (record_decision, decision_reason) = if manual_held {
        let m = prior.ok_or(Failure::Invalid("manual decision without a meeting"))?;
        (m.record_decision.clone(), m.decision_reason.clone())
    } else {
        (
            decision.decision.as_str().to_owned(),
            decision.reason.map(|r| r.as_str().to_owned()),
        )
    };
    let actor = cx.actor();
    sqlx::query(
        "UPDATE meetings.meeting SET \
           organiser_email = COALESCE($2, organiser_email), owner_user_id = $3, hosted_by_us = $4, \
           kind = $5, category = $6, record_decision = $7, decision_reason = $8, status = $9, \
           insights_state = $10, scheduled_start = $11, scheduled_end = $12, actual_start = $13, \
           actual_end = $14, version = version + 1, updated_at = $15, updated_by = $16, updated_via = $17, \
           crm_fact_version = crm_fact_version + 1 \
         WHERE id = $1",
    )
    .bind(id)
    .bind(&organiser_email)
    .bind(owner)
    .bind(hosted_by_us)
    .bind(kind.as_str())
    .bind(category.as_str())
    .bind(&record_decision)
    .bind(&decision_reason)
    .bind(status)
    .bind(insights_state)
    .bind(scheduled_start)
    .bind(scheduled_end)
    .bind(actual_start)
    .bind(actual_end)
    .bind(now)
    .bind(actor.user_id().as_uuid())
    .bind(serde_json::to_value(actor).map_err(|_| Failure::Invalid("actor"))?)
    .execute(&mut *tx)
    .await?;
    if existing.is_some() || status != "awaiting_notes" {
        meeting::write_acl(deps, &mut tx, id, status, &acl).await?;
    }

    // Participants: people with an address upsert by email; a name from a speaker is added once.
    persist_slots(&mut tx, id, &slots).await?;
    crate::crm::touch_id(deps, &mut tx, id).await?;
    // A cached calendar event of this note's event joins the meeting; the calendar's times and
    // title then lead (plan G6).
    if let Some(e) = &event_id {
        crate::calendar::resolve::adopt_cached_copies(deps, &mut tx, id, e).await?;
    }

    // The capture.
    let status_new = if skipped { "skipped" } else { "imported" };
    let summary = (!skipped).then(|| {
        note.summary_markdown
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| note.summary_text.clone())
    });
    let mut summary_changed = false;
    let (capture_id, capture_changed) = match &existing_capture {
        Some((capture, _, old_status)) => {
            let old_summary: Option<String> =
                sqlx::query_scalar("SELECT summary_md FROM meetings.capture WHERE id = $1")
                    .bind(capture)
                    .fetch_one(&mut *tx)
                    .await?;
            summary_changed = !skipped && summary.is_some() && old_summary != summary;
            sqlx::query(
                "UPDATE meetings.capture SET owner_email = $2, owner_user_id = $3, note_updated_at = $4, \
                   web_url = $5, summary_md = CASE WHEN $6 THEN NULL ELSE COALESCE($7, summary_md) END, \
                   updated_at = $8 WHERE id = $1",
            )
            .bind(capture)
            .bind(&owner_email)
            .bind(dir.users.get(&owner_email).map(UserId::as_uuid))
            .bind(note.updated_at)
            .bind(&note.web_url)
            .bind(skipped)
            .bind(&summary)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            let changed = old_status != status_new;
            if changed {
                set_capture_status(&mut tx, cx, *capture, status_new, None).await?;
            }
            (*capture, changed)
        }
        None => {
            let capture = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO meetings.capture \
                   (id, meeting_id, provider, provider_ref, owner_email, owner_user_id, note_created_at, \
                    note_updated_at, status, summary_md, web_url, created_at, updated_at) \
                 VALUES ($1, $2, 'granola', $3, $4, $5, $6, $7, $8, $9, $10, $11, $11)",
            )
            .bind(capture)
            .bind(id)
            .bind(&note_key)
            .bind(&owner_email)
            .bind(dir.users.get(&owner_email).map(UserId::as_uuid))
            .bind(note.created_at)
            .bind(note.updated_at)
            .bind(status_new)
            .bind(&summary)
            .bind(&note.web_url)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "INSERT INTO meetings.capture_event (id, capture_id, status, reason, at) \
                 VALUES ($1, $2, $3, NULL, $4)",
            )
            .bind(Uuid::now_v7())
            .bind(capture)
            .bind(status_new)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            (capture, true)
        }
    };

    // The transcript: a new version only when the content hash changes.
    let mut new_transcript: Option<(Uuid, i64, usize, usize)> = None;
    if !skipped && !segs.is_empty() {
        let current: Option<(Uuid, i64, String)> = sqlx::query_as(
            "SELECT id, version, content_hash FROM meetings.transcript WHERE capture_id = $1 AND is_current",
        )
        .bind(capture_id)
        .fetch_optional(&mut *tx)
        .await?;
        if current.as_ref().is_none_or(|c| c.2 != hash) {
            // After a purge the capture keeps empty transcript rows: numbers go on from them.
            let latest: Option<i64> = sqlx::query_scalar(
                "SELECT max(version) FROM meetings.transcript WHERE capture_id = $1",
            )
            .bind(capture_id)
            .fetch_one(&mut *tx)
            .await?;
            let version_no = latest.unwrap_or(0) + 1;
            if let Some((old, _, _)) = &current {
                sqlx::query("UPDATE meetings.transcript SET is_current = false WHERE id = $1")
                    .bind(old)
                    .execute(&mut *tx)
                    .await?;
            }
            let transcript = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO meetings.transcript \
                   (id, meeting_id, capture_id, version, provider, content_hash, started_at, is_current, created_at) \
                 VALUES ($1, $2, $3, $4, 'granola', $5, $6, true, $7)",
            )
            .bind(transcript)
            .bind(id)
            .bind(capture_id)
            .bind(version_no)
            .bind(&hash)
            .bind(first_start)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            let mut speaker_ids: HashMap<String, Uuid> = HashMap::new();
            for r in &resolved {
                if speaker_ids.contains_key(&r.label) {
                    continue;
                }
                let sid = Uuid::now_v7();
                speaker_ids.insert(r.label.clone(), sid);
                sqlx::query(
                    "INSERT INTO meetings.transcript_speaker (id, transcript_id, label, participant_id, rule) \
                     VALUES ($1, $2, $3, $4, $5)",
                )
                .bind(sid)
                .bind(transcript)
                .bind(&r.label)
                .bind(r.slot.map(|i| slots[i].id))
                .bind(r.attr.rule.as_str())
                .execute(&mut *tx)
                .await?;
            }
            let seqs: Vec<i64> = segs.iter().map(|s| s.seq).collect();
            let who: Vec<Option<Uuid>> = segs
                .iter()
                .map(|s| speaker_ids.get(&s.speaker).copied())
                .collect();
            let starts: Vec<i64> = segs.iter().map(|s| s.start_ms).collect();
            let ends: Vec<i64> = segs.iter().map(|s| s.end_ms).collect();
            let texts: Vec<&str> = segs.iter().map(|s| s.text.as_str()).collect();
            let rules: Vec<&str> = resolved.iter().map(|r| r.attr.rule.as_str()).collect();
            sqlx::query(
                "INSERT INTO meetings.transcript_segment (transcript_id, seq, speaker_id, start_ms, end_ms, text, rule) \
                 SELECT $1, * FROM UNNEST($2::bigint[], $3::uuid[], $4::bigint[], $5::bigint[], $6::text[], $7::text[])",
            )
            .bind(transcript)
            .bind(&seqs)
            .bind(&who)
            .bind(&starts)
            .bind(&ends)
            .bind(&texts)
            .bind(&rules)
            .execute(&mut *tx)
            .await?;
            new_transcript = Some((transcript, version_no, segs.len(), speaker_ids.len()));
        }
    }

    // A rule decided to skip a meeting that had been imported: what was imported goes (plan D6,
    // D12).
    let purged = skipped && had_content;
    if skipped {
        // A meeting that is skipped has no right to a native video either (CC1b D8).
        crate::recordings::purge_for_meeting(
            deps,
            &mut tx,
            cx,
            id,
            crate::recordings::PurgeReason::MeetingIneligible,
        )
        .await?;
    }
    if purged {
        crate::purge::purge_content(
            deps,
            &mut tx,
            cx,
            id,
            crate::recordings::PurgeReason::MeetingIneligible,
        )
        .await?;
    }
    // A note that makes a meeting with content private (an opt-out marker in the title, say)
    // owes its derived tasks a restriction, persisted with the transition.
    if !skipped && had_content && private && existing.as_ref().is_some_and(|m| !m.is_private()) {
        crate::derived::owe_restriction(deps, &mut tx, cx, id).await?;
    }

    // Primary capture, ACL, held, process start (plan D5, D9, D10, D11).
    let primary_changed = meeting::refresh_primary(&mut tx, id).await? && existing.is_some();
    let held_now = !skipped && prior.is_none_or(|m| m.held_at.is_none());
    let held_at = actual_start.or(scheduled_start).unwrap_or(note.created_at);
    if held_now {
        sqlx::query(
            "UPDATE meetings.meeting SET held_at = $2, held_evidence = 'capture', \
               crm_fact_version = crm_fact_version + 1 WHERE id = $1 AND held_at IS NULL",
        )
        .bind(id)
        .bind(held_at)
        .execute(&mut *tx)
        .await?;
    }
    // Calendar evidence is the weaker one: a note makes it `capture` and says so once (ADR-0046).
    let held_upgraded = !skipped
        && prior
            .is_some_and(|m| m.held_at.is_some() && m.held_evidence.as_deref() == Some("calendar"));
    if held_upgraded {
        sqlx::query("UPDATE meetings.meeting SET held_evidence = 'capture' WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    meeting::start_process(deps, &mut tx, cx, id, "transcript").await?;
    if !classified {
        let jobs = deps
            .jobs
            .get()
            .ok_or(Failure::Invalid("the jobs handle is not bound"))?;
        jobs.enqueue(
            &mut tx,
            JobDraft::new("meetings.classify", &serde_json::json!({"meeting_id": id}))
                .unique_key(&format!("classify:{id}"))
                .delay(CLASSIFY_EVERY),
        )
        .await?;
    }
    record_imported_version(
        &mut tx,
        cx,
        &note.id,
        version.max(version_of(note.updated_at)),
    )
    .await?;

    // Events, with the meeting's final ACL (plan D14).
    let facts: Facts = meeting::facts(&mut tx, id).await?;
    let key = format!("M-{number}");
    let primary = meeting::load(&mut tx, id, false).await?.primary_capture_id == Some(capture_id);
    if skipped {
        if capture_changed {
            emit(
                deps,
                &mut tx,
                &facts,
                MEETING_RECORDING_SKIPPED,
                &MeetingRecordingSkippedV2 {
                    meeting_id: id,
                    meeting: key.clone(),
                    reason: decision.reason.unwrap_or(DecisionReason::ManualSkip),
                    capture_id: Some(capture_id),
                    kind: facts.kind,
                },
            )
            .await?;
        }
    } else {
        if capture_changed || new_transcript.is_some() {
            emit(
                deps,
                &mut tx,
                &facts,
                CAPTURE_IMPORTED,
                &CaptureImportedV1 {
                    meeting_id: id,
                    meeting: key.clone(),
                    capture_id,
                    note_id: note_key.clone(),
                    primary,
                    kind: facts.kind,
                    category: facts.category.into(),
                    visibility: facts.privacy,
                    title: facts.event_title(),
                    transcript_version: new_transcript.map(|t| t.1),
                    owner_id: facts.owner,
                },
            )
            .await?;
        }
        if let Some((transcript, version_no, segments, speakers)) = new_transcript {
            emit(
                deps,
                &mut tx,
                &facts,
                MEETING_TRANSCRIBED,
                &MeetingTranscribedV1 {
                    meeting_id: id,
                    meeting: key.clone(),
                    capture_id,
                    transcript_id: transcript,
                    version: version_no,
                    segments: u32::try_from(segments).unwrap_or(u32::MAX),
                    speakers: u32::try_from(speakers).unwrap_or(u32::MAX),
                    primary,
                    kind: facts.kind,
                    category: facts.category.into(),
                    visibility: facts.privacy,
                    title: facts.event_title(),
                },
            )
            .await?;
        }
        // What search shows changed without a new transcript: tell the index (plan D16).
        let mut changed: Vec<&str> = Vec::new();
        if participants_changed {
            changed.push("participants");
        }
        if summary_changed {
            changed.push("summary");
        }
        if primary_changed {
            changed.push("primary_capture");
        }
        if !changed.is_empty() {
            crate::events::emit_updated(deps, &mut tx, id, &changed).await?;
        }
        if held_upgraded {
            crate::events::emit_updated_with(
                deps,
                &mut tx,
                id,
                &["held_evidence"],
                Some(HeldEvidence::Capture),
            )
            .await?;
        }
        if held_now {
            emit(
                deps,
                &mut tx,
                &facts,
                MEETING_HELD,
                &MeetingHeldV1 {
                    meeting_id: id,
                    meeting: key.clone(),
                    evidence: HeldEvidence::Capture,
                    held_at,
                    invitees: Vec::new(),
                    kind: facts.kind,
                    category: facts.category.into(),
                    visibility: facts.privacy,
                    title: facts.event_title(),
                },
            )
            .await?;
        }
    }
    if !skipped {
        crate::calendar::connect::prompt_missing(deps, &mut tx, id, &connected).await?;
    }
    tx.commit().await?;
    if purged {
        crate::purge::settle_tasks(deps, id).await;
    }
    Ok(())
}

fn elapsed(from: Timestamp, to: Timestamp) -> Duration {
    let secs = to.as_jiff().as_second() - from.as_jiff().as_second();
    Duration::from_secs(u64::try_from(secs).unwrap_or(0))
}

fn min_opt(a: Option<Timestamp>, b: Option<Timestamp>) -> Option<Timestamp> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

fn max_opt(a: Option<Timestamp>, b: Option<Timestamp>) -> Option<Timestamp> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
}
