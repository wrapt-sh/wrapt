//! Meeting rows as the import and the classify job read and write them: loading, the ACL
//! refresh (one place, via [`meeting_acl`]), primary capture choice and the `meetings.process`
//! start (plan D3, D5, D9, D10, D11).

use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_graph::{Acl, EntityMetaPatch};
use wrapt_meetings_api::{MeetingCategory, MeetingKind, MeetingVisibility};

use crate::acl::{AclInput, meeting_acl};
use crate::deps::MeetingsDeps;
use crate::events::Facts;
use crate::failure::Failure;
use crate::workflow::{MeetingsProcess, ProcessData};

/// The columns of `meetings.meeting` the import works with.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct MeetingRow {
    pub id: Uuid,
    pub number: i64,
    pub version: i64,
    pub title: String,
    pub source_event_id: Option<String>,
    pub organiser_email: Option<String>,
    pub conference_key: Option<String>,
    pub owner_user_id: Option<Uuid>,
    pub hosted_by_us: bool,
    pub kind: String,
    pub category: String,
    pub category_manual: bool,
    pub record_decision: String,
    pub decision_reason: Option<String>,
    pub status: String,
    pub held_at: Option<Timestamp>,
    pub held_evidence: Option<String>,
    pub primary_capture_id: Option<Uuid>,
    pub insights_state: String,
    pub processing_generation: i64,
    pub privacy: String,
    pub privacy_manual: bool,
    pub platform: String,
    pub timezone: Option<String>,
    pub scheduled_start: Option<Timestamp>,
    pub scheduled_end: Option<Timestamp>,
    pub actual_start: Option<Timestamp>,
    pub actual_end: Option<Timestamp>,
    pub visibility: String,
    pub acl_principals: Vec<Uuid>,
    pub data_class: Option<String>,
    pub decision_by: Option<Uuid>,
    pub purged_at: Option<Timestamp>,
    pub deleted_at: Option<Timestamp>,
    pub merged_into: Option<Uuid>,
    pub series_id: Option<Uuid>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    /// The meeting's project (ADR-0112); null before the backfill.
    pub project_id: Option<Uuid>,
    /// The other projects the meeting is shared with (PJ4S), the local mirror of
    /// `meetings.meeting_project`.
    pub shared_project_ids: Vec<Uuid>,
}

/// The columns of [`MeetingRow`], qualified with the alias `m`: list pages select these instead of
/// `m.*`, which also carries the CRM suggestions and other columns they never read.
pub(crate) const ROW_COLUMNS: &str = "m.id, m.number, m.version, m.title, m.source_event_id, \
    m.organiser_email, m.conference_key, m.owner_user_id, m.hosted_by_us, m.kind, m.category, \
    m.category_manual, m.record_decision, m.decision_reason, m.status, m.held_at, \
    m.held_evidence, m.primary_capture_id, m.insights_state, m.processing_generation, \
    m.privacy, m.privacy_manual, m.platform, m.timezone, m.scheduled_start, m.scheduled_end, \
    m.actual_start, m.actual_end, m.visibility, m.acl_principals, m.data_class, m.decision_by, \
    m.purged_at, m.deleted_at, m.merged_into, m.series_id, m.created_at, m.updated_at, \
    m.project_id, m.shared_project_ids";

impl MeetingRow {
    pub(crate) fn key(&self) -> String {
        format!("M-{}", self.number)
    }

    /// Private when the rule decision says so, or the owner (or an earlier import) made it so;
    /// an owner's explicit choice wins over the rule decision (plan D6, D11).
    pub(crate) fn is_private(&self) -> bool {
        effective_private(&self.privacy, self.privacy_manual, &self.record_decision)
    }

    pub(crate) fn classified(&self) -> bool {
        self.insights_state != "awaiting_classification"
    }
}

/// Effective privacy: private when the rule decision is `import_private` or `privacy` is
/// `private`, unless the owner chose it explicitly.
pub(crate) fn effective_private(privacy: &str, manual: bool, decision: &str) -> bool {
    if manual {
        privacy == "private"
    } else {
        privacy == "private" || decision == "import_private"
    }
}

pub(crate) fn privacy_of(private: bool) -> MeetingVisibility {
    if private {
        MeetingVisibility::Private
    } else {
        MeetingVisibility::Standard
    }
}

pub(crate) async fn load(tx: &mut Tx, id: Uuid, lock: bool) -> Result<MeetingRow, Failure> {
    // A lock is taken to write: the purge fence stops it (PL5, `crate::fence`).
    if lock {
        crate::fence::ensure_open(tx).await?;
    }
    let sql = if lock {
        "SELECT * FROM meetings.meeting WHERE id = $1 FOR UPDATE"
    } else {
        "SELECT * FROM meetings.meeting WHERE id = $1"
    };
    Ok(sqlx::query_as(sql).bind(id).fetch_one(&mut **tx).await?)
}

/// The internal participants with user accounts, sorted.
pub(crate) async fn internal_users(tx: &mut Tx, meeting: Uuid) -> Result<Vec<UserId>, Failure> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT user_id FROM meetings.participant \
         WHERE meeting_id = $1 AND internal AND user_id IS NOT NULL ORDER BY user_id",
    )
    .bind(meeting)
    .fetch_all(&mut **tx)
    .await?;
    Ok(ids.into_iter().map(UserId::from_uuid).collect())
}

/// The one definition of "this capture holds the meeting's content": the note is
/// imported, or its note later left the provider (`removed`) or was refused for good
/// (`failed`) after its content was imported (`content_kept`; the Wrapt copy then follows
/// Wrapt retention, ADR-0047). A purge turns both into `skipped`. Every query that means "content is present" spells exactly this
/// predicate: `status = 'imported' OR content_kept`.
pub(crate) async fn has_content(tx: &mut Tx, meeting: Uuid) -> Result<bool, Failure> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM meetings.capture c WHERE c.meeting_id = $1 \
           AND (c.status = 'imported' OR c.content_kept))",
    )
    .bind(meeting)
    .fetch_one(&mut **tx)
    .await?)
}

/// The ACL from what the database holds.
pub(crate) async fn acl_from_db(tx: &mut Tx, row: &MeetingRow) -> Result<Acl, Failure> {
    Ok(meeting_acl(&AclInput {
        has_content: has_content(tx, row.id).await?,
        has_media: crate::recordings::has_media(tx, row.id).await?,
        classified: row.classified(),
        private: row.is_private(),
        participants: internal_users(tx, row.id).await?,
        owner: row.owner_user_id.map(UserId::from_uuid),
    }))
}

/// Writes `acl` to the meeting row and its graph entity.
pub(crate) async fn write_acl(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    id: Uuid,
    status: &str,
    acl: &Acl,
) -> Result<(), Failure> {
    sqlx::query(
        "UPDATE meetings.meeting SET visibility = $2, acl_principals = $3, data_class = $4 \
         WHERE id = $1",
    )
    .bind(id)
    .bind(acl.visibility.as_str())
    .bind(&acl.principals)
    .bind(acl.data_class.map(wrapt_core::principal::DataClass::as_str))
    .execute(&mut **tx)
    .await?;
    deps.graph
        .update_entity(
            tx,
            id,
            EntityMetaPatch {
                title: None,
                chip_state: Some(Some(status.to_owned())),
                acl: Some(acl.clone()),
            },
        )
        .await?;
    // A meeting that is restricted is never shared with a project (PJ4S): the shares end in the
    // same transaction, whoever changed the audience.
    if acl.visibility == wrapt_authz::Visibility::Restricted {
        let cx = wrapt_core::Ctx::system("meetings.acl", deps.clock.clone());
        crate::share::clear_all(deps, tx, &cx, id, true).await?;
    }
    Ok(())
}

/// Recomputes and writes the ACL (failure, removal and classification paths).
pub(crate) async fn refresh_acl(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    id: Uuid,
) -> Result<MeetingRow, Failure> {
    let row = load(tx, id, true).await?;
    let acl = acl_from_db(tx, &row).await?;
    write_acl(deps, tx, id, &row.status, &acl).await?;
    // Any change of who can read the meeting ends the playback grants issued for it (CC3 review
    // M1); the call to Files follows the commit, and the recordings sweep retries it.
    let mut before = row.acl_principals.clone();
    before.sort_unstable();
    let changed = row.visibility != acl.visibility.as_str()
        || before != acl.principals
        || row.data_class.as_deref()
            != acl.data_class.map(wrapt_core::principal::DataClass::as_str);
    if changed
        && crate::recordings::mark_media_revocation(tx, id, deps.clock.now()).await?
        && let Some(jobs) = deps.jobs.get()
    {
        // Whoever changed the audience (an update, a settle, a calendar sync), the grants end
        // within seconds: the owed revocation has its own job, the sweep stays the backstop.
        crate::recordings::enqueue_revoke(&jobs, tx, id).await?;
    }
    // The CRM is asked about the participants, the owner and the privacy flags as they stand now.
    crate::crm::touch(deps, tx, &row).await?;
    Ok(row)
}

/// Chooses the primary capture (plan D5): the meeting owner's note, else the earliest created. A
/// note that left Granola with its content kept (MTG-FR-89) counts, after the notes still there.
pub(crate) async fn choose_primary(tx: &mut Tx, meeting: Uuid) -> Result<Option<Uuid>, Failure> {
    let primary: Option<Uuid> = sqlx::query_scalar(
        "SELECT c.id FROM meetings.capture c JOIN meetings.meeting m ON m.id = c.meeting_id \
         WHERE c.meeting_id = $1 AND (c.status = 'imported' OR c.content_kept) \
         ORDER BY (c.status = 'imported') DESC, \
                  (m.owner_user_id IS NOT NULL AND c.owner_user_id = m.owner_user_id) DESC, \
                  COALESCE(c.note_created_at, c.created_at), c.id \
         LIMIT 1",
    )
    .bind(meeting)
    .fetch_optional(&mut **tx)
    .await?;
    sqlx::query("UPDATE meetings.meeting SET primary_capture_id = $2 WHERE id = $1")
        .bind(meeting)
        .bind(primary)
        .execute(&mut **tx)
        .await?;
    Ok(primary)
}

/// As [`choose_primary`], and says whether the primary capture changed (plan D16: the meeting's
/// summary and transcript are the primary capture's, so search must follow).
pub(crate) async fn refresh_primary(tx: &mut Tx, meeting: Uuid) -> Result<bool, Failure> {
    let before: Option<Uuid> =
        sqlx::query_scalar("SELECT primary_capture_id FROM meetings.meeting WHERE id = $1")
            .bind(meeting)
            .fetch_one(&mut **tx)
            .await?;
    let after = choose_primary(tx, meeting).await?;
    Ok(before != after)
}

/// Re-chooses the primary capture outside an import; when it changed, bumps the version and
/// emits `meetings.meeting.updated` so the index follows (plan D16).
pub(crate) async fn announce_primary(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    meeting: Uuid,
) -> Result<(), Failure> {
    if refresh_primary(tx, meeting).await? {
        sqlx::query("UPDATE meetings.meeting SET version = version + 1 WHERE id = $1")
            .bind(meeting)
            .execute(&mut **tx)
            .await?;
        crate::events::emit_updated(deps, tx, meeting, &["primary_capture"]).await?;
    }
    Ok(())
}

/// The facts events need, from the stored row and the ACL it carries.
pub(crate) async fn facts(tx: &mut Tx, id: Uuid) -> Result<Facts, Failure> {
    let row = load(tx, id, false).await?;
    let acl = acl_from_db(tx, &row).await?;
    Ok(Facts {
        id,
        number: row.number,
        version: row.version,
        title: row.title.clone(),
        kind: MeetingKind::parse(&row.kind).unwrap_or(MeetingKind::Internal),
        category: MeetingCategory::parse(&row.category).unwrap_or(MeetingCategory::Unknown),
        privacy: privacy_of(row.is_private()),
        owner: row.owner_user_id,
        acl,
        project: row.project_id,
        shared: row.shared_project_ids.clone(),
    })
}

/// Starts `meetings.process` for the primary capture's current transcript when the meeting is
/// eligible and the transcript has not had a run (plan D9, D10). Returns whether a run started.
pub(crate) async fn start_process(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    cx: &Ctx,
    id: Uuid,
    reason: &str,
) -> Result<bool, Failure> {
    let row = load(tx, id, true).await?;
    if row.record_decision == "skip" || !row.classified() || row.is_private() {
        return Ok(false);
    }
    let Some(primary) = row.primary_capture_id else {
        return Ok(false);
    };
    let transcript: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM meetings.transcript WHERE capture_id = $1 AND is_current",
    )
    .bind(primary)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(transcript) = transcript else {
        return Ok(false);
    };
    let ran: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM meetings.process_run WHERE meeting_id = $1 AND transcript_id = $2)",
    )
    .bind(id)
    .bind(transcript)
    .fetch_one(&mut **tx)
    .await?;
    if ran {
        return Ok(false);
    }
    if deps.jobs.get().is_none() {
        // A process without a jobs registry (a tool): the next import or classify run starts it.
        tracing::warn!("meetings.process not started: the jobs handle is not bound");
        return Ok(false);
    }
    begin_run(deps, tx, cx, &row, transcript, reason, None, None).await?;
    Ok(true)
}

/// Starts the next processing generation of `row` over `transcript` in the caller's transaction
/// (plan D9): the `process_run` row, the workflow run, and the meeting's counters, together.
/// `request_key` makes a deliberate request replayable; `from` is the stage a retry starts at.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn begin_run(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    cx: &Ctx,
    row: &MeetingRow,
    transcript: Uuid,
    reason: &str,
    request_key: Option<&str>,
    from: Option<&str>,
) -> Result<i64, Failure> {
    let id = row.id;
    let jobs = deps
        .jobs
        .get()
        .ok_or(Failure::Invalid("the jobs handle is not bound"))?;
    let generation = row.processing_generation + 1;
    let data = ProcessData {
        meeting_id: id,
        transcript_id: transcript,
        generation,
        reason: reason.to_owned(),
        from: from.map(str::to_owned),
    };
    let run = jobs
        .workflows()
        .start::<MeetingsProcess>(tx, &row.key(), &data)
        .await?;
    sqlx::query(
        "INSERT INTO meetings.process_run (id, meeting_id, generation, transcript_id, reason, \
         request_key, run_id, created_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(Uuid::now_v7())
    .bind(id)
    .bind(generation)
    .bind(transcript)
    .bind(reason)
    .bind(request_key)
    .bind(run.as_uuid())
    .bind(cx.now())
    .execute(&mut **tx)
    .await?;
    sqlx::query("UPDATE meetings.transcript SET workflow_run_id = $2 WHERE id = $1")
        .bind(transcript)
        .bind(run.as_uuid())
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "UPDATE meetings.meeting SET processing_generation = $2, insights_state = 'queued', \
         version = version + 1 WHERE id = $1",
    )
    .bind(id)
    .bind(generation)
    .execute(&mut **tx)
    .await?;
    Ok(generation)
}

/// An advisory lock held to the end of the transaction, one per identity key, taken in sorted
/// order so two imports never deadlock (plan D4 "Locking").
pub(crate) async fn lock_keys(tx: &mut Tx, mut keys: Vec<String>) -> Result<(), Failure> {
    // The import and the calendar resolution may create a meeting: the purge fence stops them.
    crate::fence::ensure_open(tx).await?;
    keys.sort();
    keys.dedup();
    for key in keys {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(key)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}
