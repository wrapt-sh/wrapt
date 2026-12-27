//! The reads of the Meetings REST API (plan D17): the calls list, one meeting, a transcript window
//! and the action items across meetings. Every read goes through [`crate::access`], so what a
//! caller cannot read is absent, never an error that tells it exists.

use std::collections::{HashMap, HashSet};

use serde_json::Value;
use sqlx::{FromRow, Postgres, QueryBuilder};
use uuid::Uuid;
use wrapt_authz::{Action, ProjectDecision, ProjectFacts};
use wrapt_core::page::{Cursor, Page};
use wrapt_core::principal::Principal;
use wrapt_core::{Ctx, Date, Timestamp, Version};
use wrapt_db::Tx;
use wrapt_events::audit::{self, AuditCategory, AuditDraft, AuditOutcome};
use wrapt_graph::{LinkDirection, LinksQuery};
use wrapt_meetings_api::dto::{
    ActionItemRow, ActionItemView, ActionItemsQuery, CaptureView, ChapterView, CrmSuggestion,
    DecisionView, DiscussedIn, ImportInfo, ListMeetings, MeetingCapabilities, MeetingCompany,
    MeetingDetail, MeetingSummary, Participant, ParticipantsSummary, PersonRef, RecordingView,
    RunProvenance, SegmentView, Span, SpeakerView, StageStatus, SummaryView, TopicView,
    TranscriptQuery, TranscriptView,
};
use wrapt_meetings_api::{
    ActionItemId, ActionItemState, CaptureId, CaptureStatus, DecisionId, DecisionReason,
    DecisionState, InsightsState, MeetingCategory, MeetingKind, MeetingPlatform, MeetingStatus,
    MeetingsError, ParticipantResponse, ParticipantRole, RecordDecision, RecordingProvider,
    RecordingStatus, SpeakerRule, StageState, SummarySource, TopicKind, WhenFilter,
};

use crate::SCHEMA;
use crate::access::{
    Chips, People, decision, facts_for, from_micros, is_agent, is_owner, load_visible, micros,
    push_project_filter, push_visible, resolve_filter, unavailable, via_share_only,
};
use crate::deps::MeetingsDeps;
use crate::meeting::{MeetingRow, ROW_COLUMNS};
use crate::settings::ensure_enabled;

const DEFAULT_LIMIT: u16 = 50;
const SUMMARY_PEOPLE: usize = 5;
const TRANSCRIPT_DEFAULT: u32 = 500;
const TRANSCRIPT_MAX: u32 = 2000;
const SORT_AT: &str = "COALESCE(m.actual_start, m.scheduled_start, m.created_at)";

/// The zone a meeting's local day is computed in: `m.timezone` is free text from Google Calendar,
/// Zoom and Granola, and `AT TIME ZONE <unknown name>` is an error, so a name Postgres does not
/// know (`Pacific Standard Time`, `Not/AZone`), null or empty falls back to UTC instead of failing
/// the whole list. The valid names are read from the catalogs once per process and bound as an
/// array (`lower(m.timezone) = ANY($zones)`), not computed from `pg_timezone_names` in every
/// statement (PF-12).
static ZONE_NAMES: tokio::sync::OnceCell<Vec<String>> = tokio::sync::OnceCell::const_new();

/// The lower-cased zone names and abbreviations Postgres accepts after `AT TIME ZONE`.
async fn zone_names(deps: &MeetingsDeps, cx: &Ctx) -> Result<Vec<String>, MeetingsError> {
    ZONE_NAMES
        .get_or_try_init(|| async {
            let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
            let names: Vec<String> = sqlx::query_scalar(
                "SELECT lower(name) FROM pg_timezone_names \
                 UNION SELECT lower(abbrev) FROM pg_timezone_abbrevs",
            )
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
            tx.rollback().await.map_err(unavailable)?;
            let unique: std::collections::BTreeSet<String> = names.into_iter().collect();
            Ok(unique.into_iter().collect())
        })
        .await
        .cloned()
}

/// The zone names when a date bound needs them, read before any transaction of the request.
async fn zones_for(
    deps: &MeetingsDeps,
    cx: &Ctx,
    from: Option<Date>,
    to: Option<Date>,
) -> Result<Vec<String>, MeetingsError> {
    if from.is_none() && to.is_none() {
        return Ok(Vec::new());
    }
    zone_names(deps, cx).await
}

/// ` AND (<at> AT TIME ZONE <the meeting's zone>)::date <op> <date>`.
fn push_local_date(
    qb: &mut QueryBuilder<Postgres>,
    at: &str,
    zones: &[String],
    op: &str,
    date: Date,
) {
    qb.push(format!(
        " AND ({at} AT TIME ZONE (CASE WHEN lower(m.timezone) = ANY("
    ));
    qb.push_bind(zones.to_vec());
    qb.push(format!(") THEN m.timezone ELSE 'UTC' END))::date {op} "))
        .push_bind(date);
}

fn invalid(pointer: &str, code: &str, message: &str) -> MeetingsError {
    MeetingsError::Invalid(vec![wrapt_core::FieldError::new(pointer, code, message)])
}

fn limit_of(requested: Option<u16>) -> Result<i64, MeetingsError> {
    match requested {
        None => Ok(i64::from(DEFAULT_LIMIT)),
        Some(n) if (1..=200).contains(&n) => Ok(i64::from(n)),
        Some(_) => Err(invalid("/limit", "out_of_range", "Use 1 to 200.")),
    }
}

fn bad_cursor() -> MeetingsError {
    invalid("/cursor", "invalid_cursor", "The cursor is not valid.")
}

/// A CRM company key (`C-12`, any case) as it is stored.
pub(crate) fn company_key(text: &str) -> Option<String> {
    let text = text.trim();
    let (prefix, number) = text.split_once('-')?;
    (prefix.eq_ignore_ascii_case("c")
        && !number.is_empty()
        && number.len() <= 18
        && number.bytes().all(|b| b.is_ascii_digit()))
    .then(|| format!("C-{number}"))
}

/// A language code as it is stored and filtered: lower case, 2 to 16 letters, digits and `-`.
pub(crate) fn language_code(text: &str) -> Option<String> {
    let code = text.trim().to_lowercase();
    ((2..=16).contains(&code.len())
        && code
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))
    .then_some(code)
}

/// The meetings with an open action item: suggested or accepted, with no finished task.
pub(crate) const OPEN_ITEM: &str = "EXISTS (SELECT 1 FROM meetings.action_item oa \
    WHERE oa.meeting_id = m.id AND oa.state IN ('suggested', 'accepted') AND oa.text <> '' \
    AND COALESCE(oa.task_status, 'open') = 'open')";

/// A person named by `me`, a user id or (for participants) an address.
enum Who {
    User(Uuid),
    Email(String),
}

fn who_of(text: &str, p: &Principal, pointer: &str, emails: bool) -> Result<Who, MeetingsError> {
    let text = text.trim();
    if text == "me" {
        return Ok(Who::User(p.user_id.as_uuid()));
    }
    if let Ok(id) = text.parse::<Uuid>() {
        return Ok(Who::User(id));
    }
    if emails && text.contains('@') {
        return Ok(Who::Email(text.to_lowercase()));
    }
    Err(invalid(pointer, "invalid_value", "Use me or a user id."))
}

// ---- rows ----------------------------------------------------------------------------------

#[derive(Debug, FromRow)]
struct PartRow {
    id: Uuid,
    meeting_id: Uuid,
    display_name: String,
    email: Option<String>,
    user_id: Option<Uuid>,
    internal: bool,
    role: String,
    response: String,
    attended: bool,
    is_room: bool,
    person_ref: Option<String>,
    person_name: Option<String>,
}

/// The CRM companies of each meeting among `ids`, primary first (CC3 D6).
async fn companies_among(
    tx: &mut Tx,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, Vec<MeetingCompany>>, MeetingsError> {
    let rows: Vec<(Uuid, String, String, Option<String>, bool)> = sqlx::query_as(
        "SELECT meeting_id, company_ref, company_name, relationship, is_primary \
         FROM meetings.meeting_company WHERE meeting_id = ANY($1) \
         ORDER BY meeting_id, is_primary DESC, company_name, company_ref",
    )
    .bind(ids)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let mut by: HashMap<Uuid, Vec<MeetingCompany>> = HashMap::new();
    for (meeting, reference, name, relationship, primary) in rows {
        by.entry(meeting).or_default().push(MeetingCompany {
            reference,
            name,
            relationship: relationship.as_deref().and_then(MeetingCategory::parse),
            primary,
        });
    }
    Ok(by)
}

async fn participants_of(
    tx: &mut Tx,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, Vec<PartRow>>, MeetingsError> {
    let rows: Vec<PartRow> = sqlx::query_as(
        "SELECT id, meeting_id, display_name, email, user_id, internal, role, response, attended, \
                is_room, person_ref, person_name FROM meetings.participant WHERE meeting_id = ANY($1) \
         ORDER BY internal DESC, (role = 'organiser') DESC, lower(display_name), id",
    )
    .bind(ids)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let mut by: HashMap<Uuid, Vec<PartRow>> = HashMap::new();
    for row in rows {
        by.entry(row.meeting_id).or_default().push(row);
    }
    Ok(by)
}

fn seconds_between(a: Option<Timestamp>, b: Option<Timestamp>) -> Option<i64> {
    let (a, b) = (a?, b?);
    let secs = b.as_jiff().as_second() - a.as_jiff().as_second();
    (secs >= 0).then_some(secs)
}

async fn summary_of(
    people: &mut People<'_>,
    row: &MeetingRow,
    parts: &[PartRow],
) -> Result<MeetingSummary, MeetingsError> {
    let humans: Vec<&PartRow> = parts.iter().filter(|p| !p.is_room).collect();
    let mut shown = Vec::new();
    for part in humans.iter().take(SUMMARY_PEOPLE) {
        shown.push(
            people
                .person(
                    part.user_id,
                    &part.display_name,
                    part.email.as_deref(),
                    part.internal,
                )
                .await,
        );
    }
    let (started, ended) = if row.actual_start.is_some() {
        (row.actual_start, row.actual_end)
    } else {
        (None, None)
    };
    let duration = seconds_between(started, ended)
        .or_else(|| seconds_between(row.scheduled_start, row.scheduled_end));
    Ok(MeetingSummary {
        id: row.id,
        key: row.key(),
        title: row.title.clone(),
        scheduled_start: row.scheduled_start,
        scheduled_end: row.scheduled_end,
        started_at: row.actual_start,
        ended_at: row.actual_end,
        duration_seconds: duration,
        platform: MeetingPlatform::parse(&row.platform).unwrap_or(MeetingPlatform::Unknown),
        kind: MeetingKind::parse(&row.kind).unwrap_or(MeetingKind::Internal),
        category: MeetingCategory::parse(&row.category).unwrap_or(MeetingCategory::Unknown),
        private: row.is_private(),
        participants: ParticipantsSummary {
            total: u32::try_from(humans.len()).unwrap_or(u32::MAX),
            external: humans.iter().any(|p| !p.internal),
            people: shown,
        },
        import: ImportInfo {
            status: MeetingStatus::parse(&row.status).unwrap_or(MeetingStatus::AwaitingNotes),
            decision: RecordDecision::parse(&row.record_decision).unwrap_or(RecordDecision::Import),
            reason: row
                .decision_reason
                .as_deref()
                .and_then(DecisionReason::parse),
        },
        insights_state: InsightsState::parse(&row.insights_state).unwrap_or(InsightsState::None),
        version: Version::try_from(row.version).map_err(|_| MeetingsError::Unavailable)?,
        // Filled by the callers that read the recordings and companies (list and detail).
        has_recording: false,
        companies: Vec::new(),
        series: None,
        // Filled by the callers that read the registry's names (list and detail).
        project: None,
        shared_projects: Vec::new(),
    })
}

/// The meetings among `ids` that have a stored native recording (CC1b D11).
async fn recorded_among(tx: &mut Tx, ids: &[Uuid]) -> Result<HashSet<Uuid>, MeetingsError> {
    let rows: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT meeting_id FROM meetings.recording \
         WHERE meeting_id = ANY($1) AND status = 'stored'",
    )
    .bind(ids)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(rows.into_iter().collect())
}

fn sort_at(row: &MeetingRow) -> Timestamp {
    row.actual_start
        .or(row.scheduled_start)
        .unwrap_or(row.created_at)
}

// ---- list ----------------------------------------------------------------------------------

fn parse_pair(cursor: &Cursor) -> Result<(i64, Uuid), MeetingsError> {
    let (us, id) = cursor.as_str().split_once('_').ok_or_else(bad_cursor)?;
    Ok((
        us.parse().map_err(|_| bad_cursor())?,
        id.parse().map_err(|_| bad_cursor())?,
    ))
}

pub(crate) async fn list(
    deps: &MeetingsDeps,
    cx: &Ctx,
    q: ListMeetings,
) -> Result<Page<MeetingSummary>, MeetingsError> {
    ensure_enabled(&deps.settings, cx.principal())?;
    let p = cx.principal();
    let limit = limit_of(q.limit)?;
    let upcoming = q.when == Some(WhenFilter::Upcoming);
    let after = q.cursor.as_ref().map(parse_pair).transpose()?;
    let participant = q
        .participant
        .as_deref()
        .map(|t| who_of(t, p, "/participant", true))
        .transpose()?;
    let now = cx.now();
    let zones = zones_for(deps, cx, q.from, q.to).await?;
    let project = resolve_filter(deps, p, q.project.as_deref()).await?;

    let mut qb = QueryBuilder::<Postgres>::new(format!(
        "SELECT {ROW_COLUMNS} FROM meetings.meeting m WHERE m.merged_into IS NULL AND m.deleted_at IS NULL AND "
    ));
    push_visible(&mut qb, p, "m")?;
    push_project_filter(&mut qb, "m", project);
    if upcoming {
        qb.push(" AND m.actual_start IS NULL AND m.status <> 'cancelled' AND m.scheduled_start > ");
        qb.push_bind(now);
    } else {
        qb.push(
            " AND (m.actual_start IS NOT NULL OR m.scheduled_start IS NULL OR m.scheduled_start <= ",
        );
        qb.push_bind(now);
        qb.push(")");
    }
    if let Some(kind) = q.kind {
        qb.push(" AND m.kind = ").push_bind(kind.as_str());
    }
    if !q.category.is_empty() {
        let any: Vec<&str> = q.category.iter().map(|c| c.as_str()).collect();
        qb.push(" AND m.category = ANY(").push_bind(any).push(")");
    }
    if let Some(platform) = q.platform {
        qb.push(" AND m.platform = ").push_bind(platform.as_str());
    }
    if let Some(company) = &q.company {
        let key = company_key(company).ok_or_else(|| {
            invalid(
                "/company",
                "invalid_value",
                "Use a company key such as C-12.",
            )
        })?;
        qb.push(
            " AND EXISTS (SELECT 1 FROM meetings.meeting_company mc WHERE mc.meeting_id = m.id \
             AND mc.company_ref = ",
        )
        .push_bind(key)
        .push(")");
        // A reader who reaches a meeting only through a share does not learn its home project's
        // CRM data through this filter (PJ4S follow-up, decision 3).
        crate::access::push_not_share_only(&mut qb, p, "m");
    }
    for (kind, slug) in [("free", &q.topic), ("theme", &q.theme)] {
        if let Some(slug) = slug {
            qb.push(
                " AND EXISTS (SELECT 1 FROM meetings.meeting_topic mt \
                 JOIN meetings.topic t ON t.id = mt.topic_id \
                 WHERE mt.meeting_id = m.id AND t.kind = ",
            )
            .push_bind(kind)
            .push(" AND t.slug = ")
            .push_bind(slug.trim().to_owned())
            .push(")");
        }
    }
    if let Some(series) = q.series {
        qb.push(" AND m.series_id = ").push_bind(series);
    }
    if let Some(from) = q.from {
        push_local_date(&mut qb, SORT_AT, &zones, ">=", from);
    }
    if let Some(to) = q.to {
        push_local_date(&mut qb, SORT_AT, &zones, "<=", to);
    }
    if let Some(language) = &q.language {
        let code = language_code(language).ok_or_else(|| {
            invalid(
                "/language",
                "invalid_value",
                "Use a language code such as en.",
            )
        })?;
        qb.push(" AND m.languages @> ARRAY[")
            .push_bind(code)
            .push("]::text[]");
    }
    match q.has_open_action_items {
        Some(true) => {
            qb.push(format!(" AND {OPEN_ITEM}"));
        }
        Some(false) => {
            qb.push(format!(" AND NOT {OPEN_ITEM}"));
        }
        None => {}
    }
    match &participant {
        Some(Who::User(id)) => {
            qb.push(
                " AND EXISTS (SELECT 1 FROM meetings.participant pp WHERE pp.meeting_id = m.id \
                 AND pp.user_id = ",
            )
            .push_bind(*id)
            .push(")");
        }
        Some(Who::Email(email)) => {
            qb.push(
                " AND EXISTS (SELECT 1 FROM meetings.participant pp WHERE pp.meeting_id = m.id \
                 AND pp.email = ",
            )
            .push_bind(email.clone())
            .push(")");
        }
        None => {}
    }
    if let Some((us, id)) = after {
        let at = from_micros(us).ok_or_else(bad_cursor)?;
        let op = if upcoming { ">" } else { "<" };
        qb.push(format!(" AND ({SORT_AT}, m.id) {op} ("))
            .push_bind(at)
            .push(", ")
            .push_bind(id)
            .push(")");
    }
    let dir = if upcoming { "ASC" } else { "DESC" };
    qb.push(format!(" ORDER BY {SORT_AT} {dir}, m.id {dir} LIMIT "))
        .push_bind(limit + 1);

    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    let mut rows: Vec<MeetingRow> = qb
        .build_query_as()
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
    let more = rows.len() > usize::try_from(limit).unwrap_or(usize::MAX);
    rows.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
    let data = summary_data(&mut tx, &rows).await?;
    tx.rollback().await.map_err(unavailable)?;
    let items = summaries_from(deps, cx, &rows, data).await?;
    let next = match (more, rows.last()) {
        (true, Some(last)) => Some(Cursor::new(format!(
            "{}_{}",
            micros(sort_at(last)),
            last.id
        ))),
        _ => None,
    };
    Ok(Page::new(items, next))
}

/// The list rows of `rows`, in order: participants, recordings, companies and series filled.
pub(crate) async fn summaries(
    deps: &MeetingsDeps,
    cx: &Ctx,
    tx: &mut Tx,
    rows: &[MeetingRow],
) -> Result<Vec<MeetingSummary>, MeetingsError> {
    let data = summary_data(tx, rows).await?;
    summaries_from(deps, cx, rows, data).await
}

/// What the list rows read from the database, before the people are named.
pub(crate) struct SummaryData {
    parts: HashMap<Uuid, Vec<PartRow>>,
    recorded: HashSet<Uuid>,
    companies: HashMap<Uuid, Vec<MeetingCompany>>,
    series: HashMap<Uuid, wrapt_meetings_api::dto::SeriesRef>,
}

/// The participants, recordings, companies and series of `rows`: four statements whatever the
/// number of rows, inside the caller's transaction.
pub(crate) async fn summary_data(
    tx: &mut Tx,
    rows: &[MeetingRow],
) -> Result<SummaryData, MeetingsError> {
    let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
    let parts = participants_of(tx, &ids).await?;
    let recorded = recorded_among(tx, &ids).await?;
    let companies = companies_among(tx, &ids).await?;
    let series = crate::series::refs_among(tx, &ids)
        .await
        .map_err(unavailable)?;
    Ok(SummaryData {
        parts,
        recorded,
        companies,
        series,
    })
}

/// The list rows of `rows` from their `data`: the people shown are named by one directory lookup
/// over all rows (outside any transaction of the caller's when it has finished it).
pub(crate) async fn summaries_from(
    deps: &MeetingsDeps,
    cx: &Ctx,
    rows: &[MeetingRow],
    data: SummaryData,
) -> Result<Vec<MeetingSummary>, MeetingsError> {
    let SummaryData {
        parts,
        recorded,
        companies,
        series,
    } = data;
    let chips = Chips::load_meetings(
        deps,
        cx.principal(),
        rows.iter()
            .map(|r| (r.project_id, r.shared_project_ids.as_slice())),
    )
    .await?;
    let mut people = People::new(&deps.identity);
    let shown = parts.values().flat_map(|of| {
        of.iter()
            .filter(|p| !p.is_room)
            .take(SUMMARY_PEOPLE)
            .filter_map(|p| p.user_id)
    });
    people.preload(cx, shown.collect()).await;
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let empty = Vec::new();
        let of = parts.get(&row.id).unwrap_or(&empty);
        let mut summary = summary_of(&mut people, row, of).await?;
        summary.has_recording = recorded.contains(&row.id);
        // A reader who reaches the meeting only through a share gets no CRM-derived fields.
        summary.companies = if via_share_only(cx.principal(), row) {
            Vec::new()
        } else {
            companies
                .get(&row.id)
                .map(|c| c.iter().map(|c| c.name.clone()).collect())
                .unwrap_or_default()
        };
        summary.series = series.get(&row.id).cloned();
        summary.project = chips.of(row.project_id);
        summary.shared_projects = chips.shared_of(cx.principal(), &row.shared_project_ids);
        items.push(summary);
    }
    Ok(items)
}

// ---- one meeting ---------------------------------------------------------------------------

fn spans_of(value: &Value) -> Vec<Span> {
    value
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|s| {
                    Some(Span {
                        start_ms: s.get("start_ms")?.as_i64()?,
                        end_ms: s.get("end_ms")?.as_i64()?,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

#[derive(Debug, FromRow)]
struct ItemRow {
    id: Uuid,
    text: String,
    suggested_owner_user_id: Option<Uuid>,
    owner_side: String,
    due_date: Option<Date>,
    due_phrase: Option<String>,
    evidence_spans: Value,
    state: String,
    task_ref: Option<String>,
    edited_fields: Vec<String>,
}

async fn item_view(people: &mut People<'_>, row: ItemRow) -> ActionItemView {
    let owner = match row.suggested_owner_user_id {
        Some(user) => Some(people.person(Some(user), "", None, true).await),
        None => None,
    };
    let evidence = spans_of(&row.evidence_spans);
    ActionItemView {
        id: ActionItemId::from_uuid(row.id),
        text: row.text,
        owner,
        owner_side: row.owner_side,
        due_date: row.due_date,
        due_phrase: row.due_phrase,
        state: ActionItemState::parse(&row.state).unwrap_or(ActionItemState::Suggested),
        task_ref: row.task_ref,
        edited_fields: row.edited_fields,
        evidence_ms: evidence.first().map(|s| s.start_ms),
        evidence,
    }
}

const ITEM_COLUMNS: &str = "a.id, a.text, a.suggested_owner_user_id, a.owner_side, a.due_date, \
    a.due_phrase, a.evidence_spans, a.state, a.task_ref, a.edited_fields";

pub(crate) async fn get(
    deps: &MeetingsDeps,
    cx: &Ctx,
    key: &str,
) -> Result<MeetingDetail, MeetingsError> {
    ensure_enabled(&deps.settings, cx.principal())?;
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    let detail = detail_in(deps, cx, &mut tx, key).await;
    tx.rollback().await.map_err(unavailable)?;
    detail
}

/// The recordings of a meeting as the details show them: never the unmatched ones (plan D11).
async fn recordings_of(tx: &mut Tx, meeting: Uuid) -> Result<Vec<RecordingView>, MeetingsError> {
    #[derive(FromRow)]
    struct RecRow {
        id: Uuid,
        provider: String,
        status: String,
        started_at: Timestamp,
        ended_at: Timestamp,
        duration_ms: Option<i64>,
        size_bytes: Option<i64>,
        skip_reason: Option<String>,
        failure_reason: Option<String>,
        package_state: String,
    }
    let rows: Vec<RecRow> = sqlx::query_as(
        "SELECT id, provider, status, started_at, ended_at, duration_ms, size_bytes, skip_reason, \
                failure_reason, package_state \
         FROM meetings.recording WHERE meeting_id = $1 AND status <> 'unmatched' \
         ORDER BY started_at, id",
    )
    .bind(meeting)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(rows
        .into_iter()
        .filter_map(|r| {
            Some(RecordingView {
                id: r.id,
                provider: RecordingProvider::parse(&r.provider)?,
                status: RecordingStatus::parse(&r.status)?,
                started_at: r.started_at,
                ended_at: r.ended_at,
                duration_ms: r.duration_ms,
                size_bytes: r.size_bytes,
                skip_reason: r.skip_reason,
                failure_reason: r.failure_reason,
                package_state: (r.status == "stored").then_some(r.package_state),
            })
        })
        .collect())
}

/// The best media state among the stored recordings: a ready part wins, then one being worked on,
/// then one waiting for the toolchain, then a failure.
fn media_of(recordings: &[RecordingView]) -> Option<wrapt_meetings_api::dto::MeetingMedia> {
    let states: Vec<&str> = recordings
        .iter()
        .filter(|r| r.status == wrapt_meetings_api::RecordingStatus::Stored)
        .map(|r| r.package_state.as_deref().unwrap_or("none"))
        .collect();
    if states.is_empty() {
        return None;
    }
    let state = if states.contains(&"ready") {
        "ready"
    } else if states
        .iter()
        .any(|s| matches!(*s, "none" | "pending" | "processing"))
    {
        "processing"
    } else if states.contains(&"waiting_toolchain") {
        "waiting_toolchain"
    } else {
        "failed"
    };
    Some(wrapt_meetings_api::dto::MeetingMedia {
        state: state.to_owned(),
    })
}

async fn detail_in(
    deps: &MeetingsDeps,
    cx: &Ctx,
    tx: &mut Tx,
    key: &str,
) -> Result<MeetingDetail, MeetingsError> {
    let p = cx.principal();
    let row = load_visible(tx, p, key, false).await?;
    let id = row.id;
    let mut people = People::new(&deps.identity);
    let parts = participants_of(tx, &[id]).await?;
    let parts = parts.get(&id).map_or(&[][..], Vec::as_slice);
    // One directory lookup for the owner and everyone on the rail; the captures and action items
    // below name people from the same cache.
    people
        .preload(
            cx,
            row.owner_user_id
                .into_iter()
                .chain(
                    parts
                        .iter()
                        .filter(|p| !p.is_room)
                        .filter_map(|p| p.user_id),
                )
                .collect(),
        )
        .await;
    let mut summary_row = summary_of(&mut people, &row, parts).await?;
    let recordings = recordings_of(tx, id).await?;
    summary_row.has_recording = recordings
        .iter()
        .any(|r| r.status == wrapt_meetings_api::RecordingStatus::Stored);
    // A reader who reaches the meeting only through a project it is shared with gets no
    // CRM-derived fields: the companies, their relationship, the suggestions and the CRM people.
    let share_only = via_share_only(p, &row);
    let companies = if share_only {
        Vec::new()
    } else {
        companies_among(tx, &[id])
            .await?
            .remove(&id)
            .unwrap_or_default()
    };
    summary_row.companies = companies.iter().map(|c| c.name.clone()).collect();
    summary_row.series = crate::series::refs_among(tx, &[id])
        .await
        .map_err(unavailable)?
        .remove(&id);
    let chips = Chips::load_meetings(
        deps,
        p,
        [(row.project_id, row.shared_project_ids.as_slice())],
    )
    .await?;
    summary_row.project = chips.of(row.project_id);
    summary_row.shared_projects = chips.shared_of(p, &row.shared_project_ids);
    let suggestions: Value =
        sqlx::query_scalar("SELECT crm_suggestions FROM meetings.meeting WHERE id = $1")
            .bind(id)
            .fetch_one(&mut **tx)
            .await
            .map_err(unavailable)?;
    let crm_suggestions: Vec<CrmSuggestion> = if share_only {
        Vec::new()
    } else {
        serde_json::from_value(suggestions).unwrap_or_default()
    };

    let owner = match row.owner_user_id {
        Some(user) => Some(people.person(Some(user), "", None, true).await),
        None => None,
    };
    let mut rail = Vec::with_capacity(parts.len());
    for part in parts.iter().filter(|p| !p.is_room) {
        let person = people
            .person(
                part.user_id,
                &part.display_name,
                part.email.as_deref(),
                part.internal,
            )
            .await;
        rail.push(Participant {
            id: part.id,
            name: person.name,
            email: part.email.clone(),
            user_id: person.user_id,
            avatar_url: person.avatar_url,
            internal: part.internal,
            role: ParticipantRole::parse(&part.role).unwrap_or(ParticipantRole::Attendee),
            response: ParticipantResponse::parse(&part.response)
                .unwrap_or(ParticipantResponse::Unknown),
            attended: part.attended,
            person: match (&part.person_ref, part.internal) {
                (Some(reference), false) if !share_only => Some(PersonRef {
                    reference: reference.clone(),
                    name: part.person_name.clone().unwrap_or_default(),
                }),
                _ => None,
            },
        });
    }

    // Captures, the primary first.
    #[derive(FromRow)]
    struct CaptureRow {
        id: Uuid,
        provider_ref: String,
        status: String,
        owner_user_id: Option<Uuid>,
        owner_email: Option<String>,
        note_created_at: Option<Timestamp>,
        failure_reason: Option<String>,
        summary_md: Option<String>,
        summary_edited_md: Option<String>,
        summary_edited_by: Option<Uuid>,
        summary_edited_at: Option<Timestamp>,
        web_url: Option<String>,
        content_kept: bool,
    }
    let captures: Vec<CaptureRow> = sqlx::query_as(
        "SELECT id, provider_ref, status, owner_user_id, owner_email, note_created_at, \
                failure_reason, summary_md, summary_edited_md, summary_edited_by, \
                summary_edited_at, web_url, content_kept \
         FROM meetings.capture WHERE meeting_id = $1 \
         ORDER BY (id = $2) DESC, COALESCE(note_created_at, created_at), id",
    )
    .bind(id)
    .bind(row.primary_capture_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    people
        .preload(
            cx,
            captures
                .iter()
                .flat_map(|c| [c.owner_user_id, c.summary_edited_by])
                .flatten()
                .collect(),
        )
        .await;
    let primary = captures.iter().find(|c| {
        Some(c.id) == row.primary_capture_id && (c.status == "imported" || c.content_kept)
    });
    let summary = match primary {
        Some(c) => {
            let edited = c.summary_edited_md.is_some();
            let markdown = c.summary_edited_md.clone().or_else(|| c.summary_md.clone());
            let edited_by = match c.summary_edited_by {
                Some(u) => Some(people.person(Some(u), "", None, true).await),
                None => None,
            };
            Some(SummaryView {
                markdown,
                source: if edited {
                    SummarySource::Edited
                } else {
                    SummarySource::Granola
                },
                edited_by,
                edited_at: c.summary_edited_at,
                web_url: c.web_url.clone(),
            })
        }
        None => None,
    };
    let mut capture_views = Vec::with_capacity(captures.len());
    for c in &captures {
        let owner = match (c.owner_user_id, &c.owner_email) {
            (Some(u), email) => Some(people.person(Some(u), "", email.as_deref(), true).await),
            (None, Some(email)) => Some(people.person(None, "", Some(email), false).await),
            (None, None) => None,
        };
        capture_views.push(CaptureView {
            id: CaptureId::from_uuid(c.id),
            note_id: c.provider_ref.clone(),
            status: CaptureStatus::parse(&c.status).unwrap_or(CaptureStatus::Skipped),
            primary: Some(c.id) == row.primary_capture_id,
            owner,
            created_at: c.note_created_at,
            failure_reason: c.failure_reason.clone(),
        });
    }
    let has_content = captures
        .iter()
        .any(|c| c.status == "imported" || c.content_kept);
    let failed_capture = captures.iter().any(|c| c.status == "failed");

    // Chapters of the primary capture's current transcript.
    let chapters: Vec<ChapterView> = sqlx::query_as::<_, (Uuid, String, i64, Option<String>)>(
        "SELECT ch.id, ch.title, ch.start_ms, ch.summary FROM meetings.chapter ch \
         JOIN meetings.transcript t ON t.id = ch.transcript_id AND t.is_current \
         WHERE ch.meeting_id = $1 AND t.capture_id = $2 ORDER BY ch.seq",
    )
    .bind(id)
    .bind(row.primary_capture_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?
    .into_iter()
    .map(|(id, title, start_ms, summary)| ChapterView {
        id,
        title,
        start_ms,
        summary,
    })
    .collect();

    let decisions: Vec<DecisionView> =
        sqlx::query_as::<_, (Uuid, String, String, bool, Value, Option<String>)>(
            "SELECT id, text, state, edited, evidence_spans, dismiss_reason FROM meetings.decision \
         WHERE meeting_id = $1 AND state <> 'superseded' AND text <> '' \
         ORDER BY (state = 'active') DESC, created_at, id",
        )
        .bind(id)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?
        .into_iter()
        .map(|(id, text, state, edited, spans, reason)| DecisionView {
            id: DecisionId::from_uuid(id),
            text,
            state: DecisionState::parse(&state).unwrap_or(DecisionState::Active),
            edited,
            evidence: spans_of(&spans),
            dismiss_reason: reason,
        })
        .collect();

    let items: Vec<ItemRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {ITEM_COLUMNS} FROM meetings.action_item a WHERE a.meeting_id = $1 \
         AND a.state <> 'superseded' AND a.text <> '' \
         ORDER BY (a.task_ref IS NOT NULL), a.created_at, a.id"
    )))
    .bind(id)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    people
        .preload(
            cx,
            items
                .iter()
                .filter_map(|i| i.suggested_owner_user_id)
                .collect(),
        )
        .await;
    let unlinked = items
        .iter()
        .any(|i| i.state == "suggested" && i.task_ref.is_none());
    let mut action_items = Vec::with_capacity(items.len());
    for item in items {
        action_items.push(item_view(&mut people, item).await);
    }

    let topics: Vec<TopicView> = sqlx::query_as::<_, (String, String, String)>(
        "SELECT t.slug, t.name, t.kind FROM meetings.meeting_topic mt \
         JOIN meetings.topic t ON t.id = mt.topic_id WHERE mt.meeting_id = $1 \
         ORDER BY (t.kind = 'theme') DESC, t.position, t.name",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?
    .into_iter()
    .map(|(slug, name, kind)| TopicView {
        slug,
        name,
        kind: TopicKind::parse(&kind).unwrap_or(TopicKind::Free),
    })
    .collect();

    // The graph answers `NotFound` for a viewer it does not let see the meeting's entity (a guest
    // who attended): they read the meeting here and see no links.
    let links = match deps
        .graph
        .links(
            tx,
            p,
            id,
            &LinksQuery {
                direction: LinkDirection::In,
                kind: Some("discussed_in".to_owned()),
                ..LinksQuery::default()
            },
        )
        .await
    {
        Ok(page) => page.items,
        Err(wrapt_graph::GraphError::NotFound) => Vec::new(),
        Err(e) => return Err(unavailable(e)),
    };
    let discussed_in = links
        .into_iter()
        .map(|l| DiscussedIn {
            reference: l.other.canonical_ref.to_string(),
            title: l.other.title,
        })
        .collect();

    #[derive(FromRow)]
    struct RunRow {
        model: Option<String>,
        prompt_version: String,
        status: String,
        generation: i64,
        error_code: Option<String>,
        finished_at: Option<Timestamp>,
        pass: String,
    }
    let runs: Vec<RunRow> = sqlx::query_as(
        "SELECT model, prompt_version, status, generation, error_code, finished_at, pass \
         FROM meetings.insight_run WHERE meeting_id = $1 \
         ORDER BY started_at DESC, id DESC",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let last_run = runs
        .iter()
        .find(|r| r.pass == "insights")
        .map(|r| RunProvenance {
            model: r.model.clone(),
            prompt_version: r.prompt_version.clone(),
            status: r.status.clone(),
            generation: r.generation,
            error_code: r.error_code.clone(),
            finished_at: r.finished_at,
        });
    let topics_run = runs
        .iter()
        .find(|r| r.pass == "topics")
        .map(|r| r.status.as_str());

    let follow_ups = crate::series::followups::view(tx, p, &row, &mut people).await?;
    let source_removed: Option<Timestamp> = sqlx::query_scalar(
        "SELECT max(COALESCE((SELECT max(e.at) FROM meetings.capture_event e \
                              WHERE e.capture_id = c.id AND e.status = 'removed'), c.updated_at)) \
         FROM meetings.capture c WHERE c.meeting_id = $1 AND c.status = 'removed' AND c.content_kept",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await
    .map_err(unavailable)?;

    let drafts = drafts_of(tx, id, &mut people).await?;
    let internal_participant = parts
        .iter()
        .any(|part| part.internal && part.user_id == Some(p.user_id.as_uuid()));
    let facts = facts_for(deps, p, &row).await?;
    let capabilities = capabilities_of(p, &row, &facts, has_content, internal_participant);
    let pipeline = pipeline_of(&row, has_content, failed_capture, topics_run, unlinked);

    Ok(MeetingDetail {
        row: summary_row,
        owner,
        hosted_by_us: row.hosted_by_us,
        category_manual: row.category_manual,
        timezone: row.timezone.clone(),
        people: rail,
        companies,
        crm_suggestions,
        summary,
        chapters,
        decisions,
        action_items,
        topics,
        discussed_in,
        captures: capture_views,
        media: media_of(&recordings),
        recordings,
        follow_ups,
        drafts,
        source_removed: source_removed.map(|at| wrapt_meetings_api::dto::SourceRemoved { at }),
        last_run,
        pipeline,
        capabilities,
    })
}

/// The follow-up drafts of a meeting the reader may read, oldest first (CC3 D15).
async fn drafts_of(
    tx: &mut Tx,
    meeting: Uuid,
    people: &mut People<'_>,
) -> Result<Vec<wrapt_meetings_api::dto::MeetingDraft>, MeetingsError> {
    let rows: Vec<(Uuid, String, String, Uuid, Uuid, Timestamp)> = sqlx::query_as(
        "SELECT id, title, body_md, proposal_id, created_by, created_at \
         FROM meetings.meeting_draft WHERE meeting_id = $1 ORDER BY created_at, id",
    )
    .bind(meeting)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let mut drafts = Vec::with_capacity(rows.len());
    for (id, title, body_md, proposal_id, created_by, created_at) in rows {
        drafts.push(wrapt_meetings_api::dto::MeetingDraft {
            id,
            title,
            body_md,
            proposal_id,
            created_by: Some(people.person(Some(created_by), "", None, true).await),
            created_at,
        });
    }
    Ok(drafts)
}

/// The meeting without its content: for the person who just made it private and does not hold
/// `recordings.private` themselves, so what they read right after the change is metadata only.
pub(crate) async fn metadata_only(
    deps: &MeetingsDeps,
    cx: &Ctx,
    key: &str,
) -> Result<MeetingDetail, MeetingsError> {
    let system = Ctx::system("meetings.read", deps.clock.clone());
    let mut tx = Tx::begin(&deps.db, SCHEMA, &system)
        .await
        .map_err(unavailable)?;
    let row = load_visible(&mut tx, system.principal(), key, false).await?;
    let parts = participants_of(&mut tx, &[row.id]).await?;
    tx.rollback().await.map_err(unavailable)?;
    // Only for someone who is on the meeting's access list.
    if !row
        .acl_principals
        .iter()
        .any(|a| cx.principal().principal_ids.contains(a))
    {
        return Err(MeetingsError::NotFound);
    }
    // The project and module rules still apply (ADR-0112): only the data class is relaxed, so
    // the decision runs on the row without it.
    let mut open = row.clone();
    open.data_class = None;
    if !matches!(
        crate::access::decision(
            cx.principal(),
            &open,
            Action::Read,
            &crate::access::facts_of(&row),
        ),
        ProjectDecision::Allow
    ) {
        return Err(MeetingsError::NotFound);
    }
    let parts = parts.get(&row.id).map_or(&[][..], Vec::as_slice);
    let mut people = People::new(&deps.identity);
    people
        .preload(
            cx,
            row.owner_user_id
                .into_iter()
                .chain(
                    parts
                        .iter()
                        .filter(|p| !p.is_room)
                        .filter_map(|p| p.user_id),
                )
                .collect(),
        )
        .await;
    let summary_row = summary_of(&mut people, &row, parts).await?;
    let owner = match row.owner_user_id {
        Some(user) => Some(people.person(Some(user), "", None, true).await),
        None => None,
    };
    Ok(MeetingDetail {
        row: summary_row,
        owner,
        hosted_by_us: row.hosted_by_us,
        category_manual: row.category_manual,
        timezone: row.timezone.clone(),
        people: Vec::new(),
        companies: Vec::new(),
        crm_suggestions: Vec::new(),
        summary: None,
        chapters: Vec::new(),
        decisions: Vec::new(),
        action_items: Vec::new(),
        topics: Vec::new(),
        discussed_in: Vec::new(),
        captures: Vec::new(),
        recordings: Vec::new(),
        media: None,
        follow_ups: Vec::new(),
        drafts: Vec::new(),
        source_removed: None,
        last_run: None,
        pipeline: Vec::new(),
        capabilities: MeetingCapabilities {
            edit: false,
            owner: false,
            skip: false,
            regenerate: false,
            can_decide_crm: false,
        },
    })
}

fn capabilities_of(
    p: &Principal,
    row: &MeetingRow,
    facts: &ProjectFacts,
    has_content: bool,
    internal_participant: bool,
) -> MeetingCapabilities {
    let agent = is_agent(p);
    let can_write = !agent
        && matches!(
            decision(p, row, Action::Write, facts),
            ProjectDecision::Allow
        );
    let owner = !agent && is_owner(p, row);
    let skipped = row.record_decision == "skip";
    MeetingCapabilities {
        edit: can_write && has_content && !skipped,
        owner: owner && can_write,
        skip: can_write && (owner || (!has_content && internal_participant)),
        regenerate: can_write
            && has_content
            && !skipped
            && (owner || p.role == wrapt_core::principal::Role::Admin),
        // The CRM's Inbox recipient is the meeting owner; admins may decide too.
        can_decide_crm: !agent
            && can_write
            && (owner || p.role == wrapt_core::principal::Role::Admin),
    }
}

fn stage(stage: &str, state: StageState) -> StageStatus {
    StageStatus {
        stage: stage.to_owned(),
        state,
    }
}

/// The pipeline as the meeting shows it (plan D20), derived from what is stored.
fn pipeline_of(
    row: &MeetingRow,
    has_content: bool,
    failed_capture: bool,
    topics_run: Option<&str>,
    unlinked_items: bool,
) -> Vec<StageStatus> {
    let skipped = row.record_decision == "skip";
    let import = if has_content {
        StageState::Done
    } else if failed_capture {
        StageState::Failed
    } else if skipped {
        StageState::Skipped
    } else {
        StageState::Pending
    };
    let insights = match InsightsState::parse(&row.insights_state).unwrap_or(InsightsState::None) {
        InsightsState::Done => StageState::Done,
        InsightsState::Running => StageState::Running,
        InsightsState::Failed => StageState::Failed,
        InsightsState::WaitingEuRoute => StageState::Skipped,
        InsightsState::None | InsightsState::AwaitingClassification | InsightsState::Queued => {
            if skipped {
                StageState::Skipped
            } else {
                StageState::Pending
            }
        }
    };
    let after_insights = |state: StageState| match insights {
        StageState::Done => state,
        StageState::Failed | StageState::Skipped => StageState::Skipped,
        other => {
            if other == StageState::Running {
                StageState::Pending
            } else {
                other
            }
        }
    };
    let topics = match topics_run {
        Some("succeeded") => StageState::Done,
        Some("failed") => StageState::Failed,
        Some("running") => StageState::Running,
        _ => after_insights(StageState::Pending),
    };
    let tasks = after_insights(if unlinked_items {
        StageState::Pending
    } else {
        StageState::Done
    });
    vec![
        stage("import", import),
        stage("insights", insights),
        stage("topics", topics),
        stage("links", after_insights(StageState::Done)),
        stage("tasks", tasks),
        stage(
            "search",
            if has_content {
                StageState::Done
            } else {
                StageState::Skipped
            },
        ),
    ]
}

// ---- transcript ----------------------------------------------------------------------------

pub(crate) async fn transcript(
    deps: &MeetingsDeps,
    cx: &Ctx,
    key: &str,
    q: TranscriptQuery,
) -> Result<TranscriptView, MeetingsError> {
    ensure_enabled(&deps.settings, cx.principal())?;
    let p = cx.principal();
    let limit = match q.limit {
        None => TRANSCRIPT_DEFAULT,
        Some(n) if (1..=TRANSCRIPT_MAX).contains(&n) => n,
        Some(_) => return Err(invalid("/limit", "out_of_range", "Use 1 to 2000.")),
    };
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    let row = match load_visible(&mut tx, p, key, false).await {
        Ok(row) => row,
        Err(e) => {
            tx.rollback().await.map_err(unavailable)?;
            return Err(e);
        }
    };
    let capture = q.capture.map(|c| c.as_uuid()).or(row.primary_capture_id);
    let found: Option<(Uuid, i64)> = match capture {
        Some(capture) => sqlx::query_as(
            "SELECT t.id, t.version FROM meetings.transcript t \
             JOIN meetings.capture c ON c.id = t.capture_id \
             WHERE t.capture_id = $1 AND t.meeting_id = $2 AND t.is_current AND (c.status = 'imported' OR c.content_kept)",
        )
        .bind(capture)
        .bind(row.id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?,
        None => None,
    };
    let (Some(capture), Some((transcript, version))) = (capture, found) else {
        tx.rollback().await.map_err(unavailable)?;
        return Err(MeetingsError::NotFound);
    };

    let speakers = speakers_of(&mut tx, transcript).await?;
    let names: HashMap<Uuid, (String, SpeakerRule)> = speakers
        .iter()
        .map(|s| (s.id, (s.display_name.clone(), s.rule)))
        .collect();
    let mut qb = QueryBuilder::<Postgres>::new(
        "SELECT s.seq, s.speaker_id, s.start_ms, s.end_ms, s.text, s.rule \
         FROM meetings.transcript_segment s WHERE s.transcript_id = ",
    );
    qb.push_bind(transcript);
    if let Some(from) = q.from_ms {
        qb.push(" AND s.end_ms >= ").push_bind(from);
    }
    if let Some(to) = q.to_ms {
        qb.push(" AND s.start_ms <= ").push_bind(to);
    }
    if let Some(speaker) = q.speaker {
        qb.push(" AND s.speaker_id = ").push_bind(speaker);
    }
    qb.push(" ORDER BY s.seq LIMIT ")
        .push_bind(i64::from(limit) + 1);
    let mut lines: Vec<(i64, Option<Uuid>, i64, i64, String, String)> = qb
        .build_query_as()
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
    let cut = lines.len() > usize::try_from(limit).unwrap_or(usize::MAX);
    let next_from_ms = if cut { lines.pop().map(|l| l.2) } else { None };
    let segments: Vec<SegmentView> = lines
        .into_iter()
        .map(|(seq, speaker_id, start_ms, end_ms, text, rule)| {
            let (speaker, speaker_rule) = speaker_id
                .and_then(|s| names.get(&s).cloned())
                .unwrap_or_else(|| {
                    (
                        "Other participant".to_owned(),
                        SpeakerRule::parse(&rule).unwrap_or(SpeakerRule::Other),
                    )
                });
            SegmentView {
                seq,
                speaker_id,
                speaker,
                rule: speaker_rule,
                start_ms,
                end_ms,
                text,
            }
        })
        .collect();

    if row.is_private() {
        audit::record(
            &mut tx,
            AuditDraft::new(
                AuditCategory::SensitiveRead,
                "meetings.transcript.read",
                AuditOutcome::Success,
            )
            .subject(
                row.key()
                    .parse::<wrapt_core::refs::Ref>()
                    .map_err(|_| MeetingsError::Unavailable)?,
                row.id,
            )
            .details(serde_json::json!({
                "capture": capture,
                "from_ms": q.from_ms,
                "to_ms": q.to_ms,
                "speaker_filter": q.speaker.is_some(),
                "segments": segments.len(),
            })),
        )
        .await
        .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
    } else {
        tx.rollback().await.map_err(unavailable)?;
    }
    Ok(TranscriptView {
        capture_id: CaptureId::from_uuid(capture),
        version,
        segments,
        speakers,
        next_from_ms,
    })
}

pub(crate) async fn speakers_of(
    tx: &mut Tx,
    transcript: Uuid,
) -> Result<Vec<SpeakerView>, MeetingsError> {
    #[derive(FromRow)]
    struct SpeakerRow {
        id: Uuid,
        label: String,
        participant_id: Option<Uuid>,
        display_override: Option<String>,
        rule: String,
        person: Option<String>,
    }
    let rows: Vec<SpeakerRow> = sqlx::query_as(
        "SELECT sp.id, sp.label, sp.participant_id, sp.display_override, sp.rule, \
                NULLIF(btrim(p.display_name), '') AS person \
         FROM meetings.transcript_speaker sp \
         LEFT JOIN meetings.participant p ON p.id = sp.participant_id \
         WHERE sp.transcript_id = $1 ORDER BY sp.label, sp.id",
    )
    .bind(transcript)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(rows
        .into_iter()
        .map(|r| {
            let rule = SpeakerRule::parse(&r.rule).unwrap_or(SpeakerRule::Other);
            SpeakerView {
                id: r.id,
                display_name: r
                    .display_override
                    .filter(|n| !n.trim().is_empty())
                    .or(r.person)
                    .unwrap_or_else(|| r.label.clone()),
                label: r.label,
                rule,
                participant_id: r.participant_id,
                renamable: rule == SpeakerRule::Label && r.participant_id.is_none(),
            }
        })
        .collect())
}

// ---- action items --------------------------------------------------------------------------

pub(crate) async fn action_items(
    deps: &MeetingsDeps,
    cx: &Ctx,
    q: ActionItemsQuery,
) -> Result<Page<ActionItemRow>, MeetingsError> {
    ensure_enabled(&deps.settings, cx.principal())?;
    let p = cx.principal();
    let limit = limit_of(q.limit)?;
    let owner = q
        .owner
        .as_deref()
        .map(|t| who_of(t, p, "/owner", false))
        .transpose()?;
    let after = match &q.cursor {
        Some(c) => {
            let mut parts = c.as_str().splitn(3, '_');
            let first = parts.next().and_then(|v| v.parse::<i32>().ok());
            let at = parts.next().and_then(|v| v.parse::<i64>().ok());
            let id = parts.next().and_then(|v| v.parse::<Uuid>().ok());
            match (first, at, id) {
                (Some(h), Some(at), Some(id)) if h == 0 || h == 1 => {
                    Some((h, from_micros(at).ok_or_else(bad_cursor)?, id))
                }
                _ => return Err(bad_cursor()),
            }
        }
        None => None,
    };

    let zones = zones_for(deps, cx, q.from, q.to).await?;
    let project = resolve_filter(deps, p, q.project.as_deref()).await?;
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    let meeting_filter = match q.meeting.as_deref() {
        Some(key) => match load_visible(&mut tx, p, key, false).await {
            Ok(row) => Some(row.id),
            Err(e) => {
                tx.rollback().await.map_err(unavailable)?;
                return Err(e);
            }
        },
        None => None,
    };
    let at = "COALESCE(m.actual_start, m.scheduled_start, m.created_at)";
    let mut qb = QueryBuilder::<Postgres>::new(format!(
        "SELECT {ITEM_COLUMNS}, m.number, m.title AS meeting_title, {at} AS meeting_at, \
                (a.task_ref IS NOT NULL)::int AS has_task, m.project_id \
         FROM meetings.action_item a JOIN meetings.meeting m ON m.id = a.meeting_id \
         WHERE m.merged_into IS NULL AND m.deleted_at IS NULL AND a.text <> '' AND "
    ));
    push_visible(&mut qb, p, "m")?;
    push_project_filter(&mut qb, "m", project);
    match q.state {
        Some(state) => {
            qb.push(" AND a.state = ").push_bind(state.as_str());
        }
        None => {
            qb.push(" AND a.state <> 'superseded'");
        }
    }
    match &owner {
        Some(Who::User(user)) => {
            qb.push(" AND a.suggested_owner_user_id = ")
                .push_bind(*user);
        }
        Some(Who::Email(_)) | None => {}
    }
    if let Some(meeting) = meeting_filter {
        qb.push(" AND a.meeting_id = ").push_bind(meeting);
    }
    if let Some(from) = q.from {
        push_local_date(&mut qb, at, &zones, ">=", from);
    }
    if let Some(to) = q.to {
        push_local_date(&mut qb, at, &zones, "<=", to);
    }
    if let Some((h, when, id)) = after {
        qb.push(" AND ((a.task_ref IS NOT NULL)::int > ")
            .push_bind(h)
            .push(" OR ((a.task_ref IS NOT NULL)::int = ")
            .push_bind(h)
            .push(format!(" AND ({at}, a.id) < ("))
            .push_bind(when)
            .push(", ")
            .push_bind(id)
            .push(")))");
    }
    qb.push(format!(
        " ORDER BY (a.task_ref IS NOT NULL)::int ASC, {at} DESC, a.id DESC LIMIT "
    ))
    .push_bind(limit + 1);

    #[derive(FromRow)]
    struct Joined {
        #[sqlx(flatten)]
        item: ItemRow,
        number: i64,
        meeting_title: String,
        meeting_at: Timestamp,
        has_task: i32,
        project_id: Option<Uuid>,
    }
    let mut rows: Vec<Joined> = qb
        .build_query_as()
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
    tx.rollback().await.map_err(unavailable)?;

    let more = rows.len() > usize::try_from(limit).unwrap_or(usize::MAX);
    rows.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
    let next = match (more, rows.last()) {
        (true, Some(last)) => Some(Cursor::new(format!(
            "{}_{}_{}",
            last.has_task,
            micros(last.meeting_at),
            last.item.id
        ))),
        _ => None,
    };
    let mut people = People::new(&deps.identity);
    people
        .preload(
            cx,
            rows.iter()
                .filter_map(|r| r.item.suggested_owner_user_id)
                .collect(),
        )
        .await;
    let chips = Chips::load(deps, p, rows.iter().map(|r| r.project_id)).await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        out.push(ActionItemRow {
            meeting: format!("M-{}", r.number),
            meeting_title: r.meeting_title,
            meeting_at: Some(r.meeting_at),
            project: chips.of(r.project_id),
            item: item_view(&mut people, r.item).await,
        });
    }
    Ok(Page::new(out, next))
}

// ---- decisions across meetings and hit dates (agent tools, plan D18) -------------------------

/// What the agent tool `meetings.list_decisions` accepts.
#[derive(Debug, Clone, Default)]
pub(crate) struct DecisionsQuery {
    pub project: Option<String>,
    pub meeting: Option<String>,
    pub from: Option<Date>,
    pub to: Option<Date>,
    pub cursor: Option<Cursor>,
    pub limit: Option<u16>,
}

/// An active decision with the meeting it was taken in.
#[derive(Debug, Clone)]
pub(crate) struct DecisionRow {
    pub decision: DecisionView,
    pub meeting: String,
    pub meeting_title: String,
    pub meeting_at: Timestamp,
}

/// The active decisions of the meetings the caller may read, newest meeting first.
pub(crate) async fn decisions(
    deps: &MeetingsDeps,
    cx: &Ctx,
    q: DecisionsQuery,
) -> Result<Page<DecisionRow>, MeetingsError> {
    ensure_enabled(&deps.settings, cx.principal())?;
    let p = cx.principal();
    let limit = limit_of(q.limit)?;
    let after = q.cursor.as_ref().map(parse_pair).transpose()?;
    let zones = zones_for(deps, cx, q.from, q.to).await?;
    let project = resolve_filter(deps, p, q.project.as_deref()).await?;
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    let meeting_filter = match q.meeting.as_deref() {
        Some(key) => match load_visible(&mut tx, p, key, false).await {
            Ok(row) => Some(row.id),
            Err(e) => {
                tx.rollback().await.map_err(unavailable)?;
                return Err(e);
            }
        },
        None => None,
    };
    let mut qb = QueryBuilder::<Postgres>::new(format!(
        "SELECT d.id, d.text, d.state, d.edited, d.evidence_spans, d.dismiss_reason, m.number, \
                m.title AS meeting_title, {SORT_AT} AS meeting_at \
         FROM meetings.decision d JOIN meetings.meeting m ON m.id = d.meeting_id \
         WHERE m.merged_into IS NULL AND m.deleted_at IS NULL AND d.state = 'active' \
           AND d.text <> '' AND "
    ));
    push_visible(&mut qb, p, "m")?;
    push_project_filter(&mut qb, "m", project);
    if let Some(meeting) = meeting_filter {
        qb.push(" AND d.meeting_id = ").push_bind(meeting);
    }
    if let Some(from) = q.from {
        push_local_date(&mut qb, SORT_AT, &zones, ">=", from);
    }
    if let Some(to) = q.to {
        push_local_date(&mut qb, SORT_AT, &zones, "<=", to);
    }
    if let Some((us, id)) = after {
        let at = from_micros(us).ok_or_else(bad_cursor)?;
        qb.push(format!(" AND ({SORT_AT}, d.id) < ("))
            .push_bind(at)
            .push(", ")
            .push_bind(id)
            .push(")");
    }
    qb.push(format!(" ORDER BY {SORT_AT} DESC, d.id DESC LIMIT "))
        .push_bind(limit + 1);
    #[derive(FromRow)]
    struct Joined {
        id: Uuid,
        text: String,
        state: String,
        edited: bool,
        evidence_spans: Value,
        dismiss_reason: Option<String>,
        number: i64,
        meeting_title: String,
        meeting_at: Timestamp,
    }
    let mut rows: Vec<Joined> = qb
        .build_query_as()
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
    tx.rollback().await.map_err(unavailable)?;
    let more = rows.len() > usize::try_from(limit).unwrap_or(usize::MAX);
    rows.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
    let next = match (more, rows.last()) {
        (true, Some(last)) => Some(Cursor::new(format!(
            "{}_{}",
            micros(last.meeting_at),
            last.id
        ))),
        _ => None,
    };
    let items = rows
        .into_iter()
        .map(|r| DecisionRow {
            decision: DecisionView {
                id: DecisionId::from_uuid(r.id),
                text: r.text,
                state: DecisionState::parse(&r.state).unwrap_or(DecisionState::Active),
                edited: r.edited,
                evidence: spans_of(&r.evidence_spans),
                dismiss_reason: r.dismiss_reason,
            },
            meeting: format!("M-{}", r.number),
            meeting_title: r.meeting_title,
            meeting_at: r.meeting_at,
        })
        .collect();
    Ok(Page::new(items, next))
}

/// When each of the meetings `keys` took place, for the ones the caller may read.
pub(crate) async fn occurred_at(
    deps: &MeetingsDeps,
    cx: &Ctx,
    keys: &[String],
) -> Result<HashMap<String, Timestamp>, MeetingsError> {
    let numbers: Vec<i64> = keys
        .iter()
        .filter_map(|k| crate::access::number_of(k))
        .collect();
    if numbers.is_empty() {
        return Ok(HashMap::new());
    }
    let mut qb = QueryBuilder::<Postgres>::new(format!(
        "SELECT m.number, {SORT_AT} FROM meetings.meeting m \
         WHERE m.merged_into IS NULL AND m.deleted_at IS NULL AND m.number = ANY("
    ));
    qb.push_bind(numbers).push(") AND ");
    push_visible(&mut qb, cx.principal(), "m")?;
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    let rows: Vec<(i64, Timestamp)> = qb
        .build_query_as()
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
    tx.rollback().await.map_err(unavailable)?;
    Ok(rows
        .into_iter()
        .map(|(n, at)| (format!("M-{n}"), at))
        .collect())
}
