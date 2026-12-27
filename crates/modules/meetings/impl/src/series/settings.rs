//! Series settings and their REST reads (CC3 plan D8, D12): the list of series a reader can see,
//! one series with its visible occurrences, and the permissioned change of its settings.

use std::collections::HashSet;

use sqlx::{FromRow, Postgres, QueryBuilder};
use uuid::Uuid;
use wrapt_core::page::{Cursor, Page};
use wrapt_core::principal::{Principal, Role};
use wrapt_core::{Ctx, Timestamp, Version};
use wrapt_db::Tx;
use wrapt_meetings_api::dto::{
    ListSeries, PatchSeries, SeriesDetail, SeriesSettings, SeriesSummary,
};
use wrapt_meetings_api::{MeetingsError, SeriesImportMode};

use crate::SCHEMA;
use crate::access::{
    Chips, People, ProjectFilter, is_agent, push_project_filter, push_visible, resolve_filter,
    unavailable,
};
use crate::deps::MeetingsDeps;
use crate::meeting::MeetingRow;
use crate::settings::ensure_enabled;

const DEFAULT_LIMIT: u16 = 50;
const DETAIL_MAX: i64 = 500;
const SORT_AT: &str = "COALESCE(m.actual_start, m.scheduled_start, m.created_at)";

#[derive(Debug, FromRow)]
struct SeriesRow {
    id: Uuid,
    project_id: Option<Uuid>,
    title: String,
    organiser_email: Option<String>,
    import_mode: String,
    one_on_one_standard: bool,
    auto_create_tasks: bool,
    version: i64,
    occurrences: i64,
    last: Option<Timestamp>,
    next: Option<Timestamp>,
}

/// How a caller stands to a series.
#[derive(Debug, Clone, Copy, Default)]
struct Standing {
    organiser: bool,
    admin: bool,
    attendee: bool,
}

impl Standing {
    fn can_edit(self) -> bool {
        self.organiser || self.admin
    }

    fn can_restrict(self) -> bool {
        self.can_edit() || self.attendee
    }
}

const fn rank(mode: SeriesImportMode) -> u8 {
    match mode {
        SeriesImportMode::Default => 0,
        SeriesImportMode::Private => 1,
        SeriesImportMode::Skip => 2,
    }
}

fn invalid(pointer: &str, code: &str, message: &str) -> MeetingsError {
    MeetingsError::Invalid(vec![wrapt_core::FieldError::new(pointer, code, message)])
}

fn limit_of(requested: Option<u16>) -> Result<i64, MeetingsError> {
    match requested {
        None => Ok(i64::from(DEFAULT_LIMIT)),
        Some(n) if (1..=200).contains(&n) => Ok(i64::from(n)),
        Some(_) => Err(invalid("/limit", "out_of_range", "The limit is 1 to 200.")),
    }
}

/// The caller's address, lowercase; `None` for a user that is gone.
async fn email_of(deps: &MeetingsDeps, p: &Principal) -> Option<String> {
    match deps.identity.user(p.user_id).await {
        Ok(user) => user.map(|u| u.email.to_lowercase()),
        Err(e) => {
            tracing::warn!(error = %e, "a user lookup failed");
            None
        }
    }
}

/// The caller's standing to each of `rows`: the organiser (their address is the series'
/// organiser), an admin, an internal attendee of some occurrence. Agents have none.
async fn standing_of(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    p: &Principal,
    rows: &[SeriesRow],
) -> Result<Vec<Standing>, MeetingsError> {
    if is_agent(p) {
        return Ok(vec![Standing::default(); rows.len()]);
    }
    let me = email_of(deps, p).await;
    let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
    let attending: HashSet<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT m.series_id FROM meetings.participant pp \
         JOIN meetings.meeting m ON m.id = pp.meeting_id \
         WHERE m.series_id = ANY($1) AND pp.user_id = $2 AND pp.internal",
    )
    .bind(&ids)
    .bind(p.user_id.as_uuid())
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?
    .into_iter()
    .collect();
    Ok(rows
        .iter()
        .map(|r| Standing {
            organiser: me.is_some() && r.organiser_email.as_deref().map(str::to_lowercase) == me,
            admin: p.role == Role::Admin,
            attendee: attending.contains(&r.id),
        })
        .collect())
}

async fn summary_of(
    deps: &MeetingsDeps,
    people: &mut People<'_>,
    row: &SeriesRow,
    standing: Standing,
    chips: &Chips,
) -> Result<SeriesSummary, MeetingsError> {
    let organiser = match row.organiser_email.as_deref().filter(|e| !e.is_empty()) {
        Some(email) => {
            let user = deps
                .identity
                .users_by_email(&[email.to_owned()])
                .await
                .map_err(unavailable)?
                .into_values()
                .next();
            Some(
                people
                    .person(user.map(|u| u.as_uuid()), "", Some(email), user.is_some())
                    .await,
            )
        }
        None => None,
    };
    Ok(SeriesSummary {
        id: row.id,
        title: row.title.clone(),
        organiser,
        last_occurrence: row.last,
        next_occurrence: row.next,
        occurrences: u32::try_from(row.occurrences).unwrap_or(u32::MAX),
        settings: SeriesSettings {
            import_mode: SeriesImportMode::parse(&row.import_mode)
                .unwrap_or(SeriesImportMode::Default),
            one_on_one_standard: row.one_on_one_standard,
            auto_create_tasks: row.auto_create_tasks,
        },
        version: Version::try_from(row.version).map_err(|_| MeetingsError::Unavailable)?,
        can_edit: standing.can_edit(),
        can_restrict: standing.can_restrict(),
        project: chips.of(row.project_id),
    })
}

/// The select shared by the list and one series: the series with its visible occurrences.
fn push_select(
    qb: &mut QueryBuilder<Postgres>,
    p: &Principal,
    now: Timestamp,
    project: ProjectFilter,
) -> Result<(), MeetingsError> {
    qb.push(format!(
        "SELECT s.id, s.project_id, s.title, s.organiser_email, s.import_mode, s.one_on_one_standard, \
                s.auto_create_tasks, s.version, count(*) AS occurrences, \
                max({SORT_AT}) FILTER (WHERE {SORT_AT} <= "
    ));
    qb.push_bind(now);
    qb.push(format!(
        ") AS last, min({SORT_AT}) FILTER (WHERE {SORT_AT} > "
    ));
    qb.push_bind(now);
    qb.push(
        " AND m.status <> 'cancelled') AS next FROM meetings.series s \
         JOIN meetings.meeting m ON m.series_id = s.id AND m.merged_into IS NULL \
           AND m.deleted_at IS NULL AND ",
    );
    push_visible(qb, p, "m")?;
    push_project_filter(qb, "m", project);
    Ok(())
}

pub(crate) async fn list(
    deps: &MeetingsDeps,
    cx: &Ctx,
    q: ListSeries,
) -> Result<Page<SeriesSummary>, MeetingsError> {
    ensure_enabled(&deps.settings, cx.principal())?;
    let p = cx.principal();
    let limit = limit_of(q.limit)?;
    let after: Option<Uuid> = q
        .cursor
        .as_ref()
        .map(|c| {
            c.as_str()
                .parse()
                .map_err(|_| invalid("/cursor", "invalid_cursor", "The cursor is not valid."))
        })
        .transpose()?;
    let project = resolve_filter(deps, p, q.project.as_deref()).await?;
    let mut qb = QueryBuilder::<Postgres>::new("");
    push_select(&mut qb, p, cx.now(), project)?;
    if let Some(id) = after {
        qb.push(
            " WHERE (lower(s.title), s.id) > (SELECT lower(a.title), a.id FROM meetings.series a \
             WHERE a.id = ",
        )
        .push_bind(id)
        .push(")");
    }
    qb.push(" GROUP BY s.id ORDER BY lower(s.title), s.id LIMIT ")
        .push_bind(limit + 1);
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    let mut rows: Vec<SeriesRow> = qb
        .build_query_as()
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
    let more = rows.len() > usize::try_from(limit).unwrap_or(usize::MAX);
    rows.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
    let standing = standing_of(deps, &mut tx, p, &rows).await?;
    tx.rollback().await.map_err(unavailable)?;
    let next = match (more, rows.last()) {
        (true, Some(last)) => Some(Cursor::new(last.id.to_string())),
        _ => None,
    };
    let chips = Chips::load(deps, p, rows.iter().map(|r| r.project_id)).await?;
    let mut people = People::new(&deps.identity);
    let mut items = Vec::with_capacity(rows.len());
    for (row, st) in rows.iter().zip(standing) {
        items.push(summary_of(deps, &mut people, row, st, &chips).await?);
    }
    Ok(Page::new(items, next))
}

/// One series the caller can see, with its standing; `NotFound` without a visible occurrence.
async fn load(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    cx: &Ctx,
    id: Uuid,
    lock: bool,
) -> Result<(SeriesRow, Standing), MeetingsError> {
    let p = cx.principal();
    if lock {
        sqlx::query("SELECT id FROM meetings.series WHERE id = $1 FOR UPDATE")
            .bind(id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(unavailable)?;
    }
    let mut qb = QueryBuilder::<Postgres>::new("");
    push_select(&mut qb, p, cx.now(), ProjectFilter::Any)?;
    qb.push(" WHERE s.id = ")
        .push_bind(id)
        .push(" GROUP BY s.id");
    let row: SeriesRow = qb
        .build_query_as()
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?
        .ok_or(MeetingsError::NotFound)?;
    let standing = standing_of(deps, tx, p, std::slice::from_ref(&row))
        .await?
        .remove(0);
    Ok((row, standing))
}

async fn detail_in(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    cx: &Ctx,
    id: Uuid,
) -> Result<SeriesDetail, MeetingsError> {
    let (row, standing) = load(deps, tx, cx, id, false).await?;
    let mut qb = QueryBuilder::<Postgres>::new(format!(
        "SELECT {} FROM meetings.meeting m WHERE m.merged_into IS NULL AND m.deleted_at IS NULL \
         AND m.series_id = ",
        crate::meeting::ROW_COLUMNS
    ));
    qb.push_bind(id).push(" AND ");
    push_visible(&mut qb, cx.principal(), "m")?;
    qb.push(format!(" ORDER BY {SORT_AT} DESC, m.id DESC LIMIT "))
        .push_bind(DETAIL_MAX);
    let rows: Vec<MeetingRow> = qb
        .build_query_as()
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
    let meetings = crate::read::summaries(deps, cx, tx, &rows).await?;
    let mut people = People::new(&deps.identity);
    let chips = Chips::load(deps, cx.principal(), [row.project_id]).await?;
    Ok(SeriesDetail {
        row: summary_of(deps, &mut people, &row, standing, &chips).await?,
        meetings,
    })
}

pub(crate) async fn get(
    deps: &MeetingsDeps,
    cx: &Ctx,
    id: Uuid,
) -> Result<SeriesDetail, MeetingsError> {
    ensure_enabled(&deps.settings, cx.principal())?;
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    let detail = detail_in(deps, &mut tx, cx, id).await;
    tx.rollback().await.map_err(unavailable)?;
    detail
}

/// Queues the resolver of every occurrence that starts later or has no imported content, so the
/// new settings reach it through the calendar path. Past meetings with notes keep their decision
/// (D8).
async fn requeue(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    series: Uuid,
    version: i64,
    now: Timestamp,
) -> Result<(), MeetingsError> {
    let copies: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT DISTINCT e.owner_user_id, e.event_id FROM meetings.meeting m \
         JOIN meetings.calendar_event_link l ON l.meeting_id = m.id \
         JOIN meetings.calendar_event e ON e.id = l.calendar_event_id \
         WHERE m.series_id = $1 AND m.merged_into IS NULL AND m.deleted_at IS NULL \
           AND (COALESCE(m.scheduled_start, m.actual_start) > $2 \
                OR NOT EXISTS (SELECT 1 FROM meetings.capture c WHERE c.meeting_id = m.id \
                               AND (c.status = 'imported' OR c.content_kept))) \
         ORDER BY e.owner_user_id, e.event_id",
    )
    .bind(series)
    .bind(now)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let jobs = deps.jobs.get().ok_or(MeetingsError::Unavailable)?;
    for (owner, event) in copies {
        jobs.enqueue(
            tx,
            crate::calendar::event_job_draft(owner, &event, &format!("series:{version}")),
        )
        .await
        .map_err(unavailable)?;
    }
    Ok(())
}

/// A change of settings reaches every occurrence of the series, so the caller needs the series'
/// project and the project of each occurrence (ADR-0112): one they do not belong to answers
/// `NotFound`, an archived one `ProjectArchived`. Nothing applies while isolation is off. A null
/// project (before the backfill) is not checked.
async fn require_projects(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    p: &Principal,
    row: &SeriesRow,
) -> Result<(), MeetingsError> {
    if !p.projects.is_scoped() {
        return Ok(());
    }
    let mut projects: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT project_id FROM meetings.meeting WHERE series_id = $1 \
           AND merged_into IS NULL AND deleted_at IS NULL AND project_id IS NOT NULL",
    )
    .bind(row.id)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    projects.extend(row.project_id);
    projects.sort_unstable();
    projects.dedup();
    if projects.iter().any(|id| !p.projects.contains(*id)) {
        return Err(MeetingsError::NotFound);
    }
    let found = deps
        .projects
        .find_many(&projects)
        .await
        .map_err(|_| MeetingsError::Unavailable)?;
    if found
        .iter()
        .any(|r| r.project.status == wrapt_projects_api::ProjectStatus::Archived)
    {
        return Err(MeetingsError::ProjectArchived);
    }
    Ok(())
}

pub(crate) async fn update(
    deps: &MeetingsDeps,
    cx: &Ctx,
    id: Uuid,
    patch: PatchSeries,
    expected: Option<Version>,
) -> Result<SeriesDetail, MeetingsError> {
    ensure_enabled(&deps.settings, cx.principal())?;
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    update_in(deps, cx, &mut tx, id, patch, expected).await?;
    let detail = detail_in(deps, &mut tx, cx, id).await?;
    tx.commit().await.map_err(unavailable)?;
    Ok(detail)
}

/// [`update`] in the caller's transaction (the apply handler's, which also holds its ledger
/// row). The caller checks the switch. Returns the series' version after.
pub(crate) async fn update_in(
    deps: &MeetingsDeps,
    cx: &Ctx,
    tx: &mut Tx,
    id: Uuid,
    patch: PatchSeries,
    expected: Option<Version>,
) -> Result<Version, MeetingsError> {
    let p = cx.principal();
    if is_agent(p) {
        return Err(MeetingsError::Forbidden);
    }
    if patch.import_mode.is_none()
        && patch.one_on_one_standard.is_none()
        && patch.auto_create_tasks.is_none()
    {
        return Err(invalid("/", "empty_patch", "Name a setting to change."));
    }
    let (row, standing) = load(deps, tx, cx, id, true).await?;
    require_projects(deps, tx, p, &row).await?;
    if !standing.can_restrict() {
        return Err(MeetingsError::Forbidden);
    }
    let current_mode =
        SeriesImportMode::parse(&row.import_mode).unwrap_or(SeriesImportMode::Default);
    let mode = patch.import_mode.filter(|m| *m != current_mode);
    let one = patch
        .one_on_one_standard
        .filter(|v| *v != row.one_on_one_standard);
    let auto = patch
        .auto_create_tasks
        .filter(|v| *v != row.auto_create_tasks);

    // Who may change what (D8).
    if let Some(m) = mode
        && !standing.can_edit()
        && rank(m) <= rank(current_mode)
    {
        return Err(MeetingsError::Forbidden);
    }
    if one.is_some() && !standing.can_edit() {
        return Err(MeetingsError::Forbidden);
    }
    if auto.is_some() && !standing.organiser {
        return Err(MeetingsError::Forbidden);
    }
    let current = Version::try_from(row.version).map_err(|_| MeetingsError::Unavailable)?;
    if expected.is_some_and(|v| v != current) {
        return Err(MeetingsError::VersionConflict { current });
    }
    if auto == Some(true) {
        let external: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM meetings.meeting WHERE series_id = $1 \
               AND merged_into IS NULL AND deleted_at IS NULL AND kind = 'external')",
        )
        .bind(id)
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)?;
        if external {
            return Err(invalid(
                "/auto_create_tasks",
                "external_series",
                "Tasks are created automatically only for a series whose meetings are all internal.",
            ));
        }
    }

    if mode.is_some() || one.is_some() || auto.is_some() {
        let version = row.version + 1;
        sqlx::query(
            "UPDATE meetings.series SET import_mode = COALESCE($2, import_mode), \
               one_on_one_standard = COALESCE($3, one_on_one_standard), \
               auto_create_tasks = COALESCE($4, auto_create_tasks), \
               version = $5, updated_by = $6, updated_at = $7 WHERE id = $1",
        )
        .bind(id)
        .bind(mode.map(SeriesImportMode::as_str))
        .bind(one)
        .bind(auto)
        .bind(version)
        .bind(p.user_id.as_uuid())
        .bind(cx.now())
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
        if mode.is_some() || one.is_some() {
            requeue(deps, tx, id, version, cx.now()).await?;
        }
    }
    Version::try_from(row.version + i64::from(mode.is_some() || one.is_some() || auto.is_some()))
        .map_err(|_| MeetingsError::Unavailable)
}
