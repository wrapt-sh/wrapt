//! The recorder status (plan D17, PRD-03 section 6): whether Granola and the caller's Google
//! Calendar are connected, the import rules that apply, and what the last 30 days brought.
//! Connection status only: no account names, scopes or secrets come through.

use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_integrations_api::{Connection, Status};
use wrapt_meetings_api::MeetingsError;
use wrapt_meetings_api::dto::{
    RecorderConnection, RecorderCoverage, RecorderRules, RecorderStatus, RecorderToolchain,
};

use crate::SCHEMA;
use crate::access::{ProjectFilter, is_agent, resolve_one, unavailable};
use crate::deps::MeetingsDeps;
use crate::settings::{IMPORT_HOSTED_BY_OTHERS, OPT_OUT_ACTION, OPT_OUT_MARKERS, ensure_enabled};

const WINDOW_DAYS: i64 = 30;

/// The shared-note coverage (CC3 D16, MTG-FR-86). Eligible: a calendar meeting that ended between
/// $1 and $2 (30 days to 24 hours ago), with a Meet or Zoom conference, at least one internal
/// attendee, no private or confidential calendar copy, and not declined by every internal
/// invitee. Covered: Granola content first imported within 24 hours of the end.
const COVERAGE: &str = "\
WITH eligible AS ( \
  SELECT m.id, COALESCE(m.scheduled_end, m.actual_end) AS ended \
  FROM meetings.meeting m \
  WHERE m.merged_into IS NULL AND m.deleted_at IS NULL AND m.status <> 'cancelled' \
    AND ($3::uuid IS NULL OR m.project_id = $3) \
    AND m.platform IN ('meet', 'zoom') \
    AND COALESCE(m.scheduled_end, m.actual_end) BETWEEN $1 AND $2 \
    AND EXISTS (SELECT 1 FROM meetings.calendar_event_link l WHERE l.meeting_id = m.id) \
    AND NOT EXISTS (SELECT 1 FROM meetings.calendar_event_link l \
          JOIN meetings.calendar_event e ON e.id = l.calendar_event_id \
          WHERE l.meeting_id = m.id AND e.visibility IN ('private', 'confidential') \
            AND e.status <> 'cancelled') \
    AND EXISTS (SELECT 1 FROM meetings.participant p \
          WHERE p.meeting_id = m.id AND p.internal AND NOT p.is_room) \
    AND NOT (EXISTS (SELECT 1 FROM meetings.participant p \
          WHERE p.meeting_id = m.id AND p.internal AND NOT p.is_room \
            AND p.role IN ('organiser', 'invitee')) \
      AND NOT EXISTS (SELECT 1 FROM meetings.participant p \
          WHERE p.meeting_id = m.id AND p.internal AND NOT p.is_room \
            AND p.role IN ('organiser', 'invitee') AND p.response <> 'declined')) \
) \
SELECT count(*), \
       count(*) FILTER (WHERE EXISTS (SELECT 1 FROM meetings.capture c \
         WHERE c.meeting_id = eligible.id AND c.provider = 'granola' \
           AND (c.status = 'imported' OR c.content_kept) \
           AND c.created_at <= eligible.ended + interval '24 hours')) \
FROM eligible";

/// One entry of the page: the health of the provider's connections, whether any exists and when
/// the last sync finished.
fn entry(provider: &str, connections: &[&Connection]) -> RecorderConnection {
    RecorderConnection {
        provider: provider.into(),
        status: health(connections).into(),
        configured: Some(!connections.is_empty()),
        last_sync_at: connections
            .iter()
            .flat_map(|c| c.streams.iter())
            .filter_map(|s| s.last_success_at)
            .max(),
    }
}

/// `connected` when one is active, `attention` when only broken ones exist, else `not_connected`.
fn health(connections: &[&Connection]) -> &'static str {
    if connections.iter().any(|c| c.status == Status::Active) {
        "connected"
    } else if connections.is_empty() {
        "not_connected"
    } else {
        "attention"
    }
}

pub(crate) async fn recorder(
    deps: &MeetingsDeps,
    cx: &Ctx,
    project: Option<&str>,
) -> Result<RecorderStatus, MeetingsError> {
    ensure_enabled(&deps.settings, cx.principal())?;
    let p = cx.principal();
    if is_agent(p) || p.role == wrapt_core::principal::Role::Guest {
        return Err(MeetingsError::Forbidden);
    }
    // Every count below is over the meetings of one project (PJ4 decision 11): a meeting in a
    // project the caller does not reach never changes the numbers. `None`: isolation is off.
    let project: Option<Uuid> = match resolve_one(deps, p, project).await? {
        ProjectFilter::One(id) => Some(id),
        ProjectFilter::Any => None,
    };
    // The connections as the platform sees them, narrowed to what this page says.
    let system = Ctx::system("meetings.recorder", deps.clock.clone());
    let listed = deps.integrations.list_connections(&system).await;
    let connections = match &listed {
        Ok(all) => {
            let granola: Vec<&Connection> =
                all.iter().filter(|c| c.provider == "granola").collect();
            let google: Vec<&Connection> = all
                .iter()
                .filter(|c| {
                    c.provider == "google" && c.owner.as_ref().is_some_and(|o| o.id == p.user_id)
                })
                .collect();
            let zoom: Vec<&Connection> = all.iter().filter(|c| c.provider == "zoom").collect();
            vec![
                entry("granola", &granola),
                entry("google", &google),
                entry("zoom", &zoom),
            ]
        }
        Err(e) => {
            tracing::warn!(error = %e, "the connection list was not available");
            ["granola", "google", "zoom"]
                .iter()
                .map(|provider| RecorderConnection {
                    provider: (*provider).into(),
                    status: "unknown".into(),
                    configured: None,
                    last_sync_at: None,
                })
                .collect()
        }
    };

    let since = wrapt_core::Timestamp::from_jiff(
        cx.now().as_jiff() - jiff::SignedDuration::from_hours(24 * WINDOW_DAYS),
    );
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    let imported: i64 = sqlx::query_scalar(
        "SELECT count(DISTINCT c.meeting_id) FROM meetings.capture c \
         JOIN meetings.meeting m ON m.id = c.meeting_id \
         WHERE c.status = 'imported' AND c.created_at >= $1 \
           AND ($2::uuid IS NULL OR m.project_id = $2)",
    )
    .bind(since)
    .bind(project)
    .fetch_one(&mut *tx)
    .await
    .map_err(unavailable)?;
    let failed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM meetings.capture c \
         JOIN meetings.meeting m ON m.id = c.meeting_id \
         WHERE c.status = 'failed' AND c.updated_at >= $1 \
           AND ($2::uuid IS NULL OR m.project_id = $2)",
    )
    .bind(since)
    .bind(project)
    .fetch_one(&mut *tx)
    .await
    .map_err(unavailable)?;
    let skipped: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM meetings.meeting WHERE record_decision = 'skip' \
         AND merged_into IS NULL AND updated_at >= $1 \
         AND ($2::uuid IS NULL OR project_id = $2)",
    )
    .bind(since)
    .bind(project)
    .fetch_one(&mut *tx)
    .await
    .map_err(unavailable)?;
    let until =
        wrapt_core::Timestamp::from_jiff(cx.now().as_jiff() - jiff::SignedDuration::from_hours(24));
    let (eligible, covered): (i64, i64) = sqlx::query_as(COVERAGE)
        .bind(since)
        .bind(until)
        .bind(project)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
    tx.rollback().await.map_err(unavailable)?;

    let count = |n: i64| u32::try_from(n).unwrap_or(u32::MAX);
    Ok(RecorderStatus {
        enabled: true,
        connections,
        rules: RecorderRules {
            opt_out_markers: deps.settings.get(&OPT_OUT_MARKERS).0,
            opt_out_action: deps.settings.get(&OPT_OUT_ACTION),
            import_hosted_by_others: deps.settings.get(&IMPORT_HOSTED_BY_OTHERS),
        },
        imported_30d: count(imported),
        failed_30d: count(failed),
        skipped_30d: count(skipped),
        coverage: Some(RecorderCoverage {
            window_days: u32::try_from(WINDOW_DAYS).unwrap_or(30),
            eligible: count(eligible),
            covered: count(covered),
            share: (eligible > 0).then(|| {
                #[allow(clippy::cast_precision_loss)]
                let share = covered as f64 / eligible as f64;
                share
            }),
        }),
        media_toolchain: {
            let toolchain = deps.files.media_toolchain();
            Some(RecorderToolchain {
                mode: toolchain.mode,
                available: toolchain.available,
            })
        },
    })
}
