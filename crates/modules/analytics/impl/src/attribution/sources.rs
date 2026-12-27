//! The automatic annotation sources (ADR-0069 §1, PA-FR-42, plan DT6 D3): new app versions, done
//! tasks and launched campaigns. Each one inserts through the registry's dedupe key, so every
//! source is idempotent and a rerun, a replayed event or an overlapping run adds nothing.

use std::collections::BTreeMap;

use jiff::civil::Date;
use uuid::Uuid;
use wrapt_analytics_api::{
    AnalyticsError, AnnotationKind, AnnotationOrigin, AnnotationScope, AutoAnnotation,
};
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_tasks_api::{
    ChangedSince, CodeLinkState, StatusCategory, Task, TaskStatus, TasksError, TasksService,
};

use crate::ENABLED;
use crate::identity::job::{read_cursor, write_cursor};
use crate::service::{Service, unavailable};

/// The cursor of the app-version job: the start of the next UTC day to evaluate.
pub(crate) const VERSION_CURSOR_JOB: &str = "analytics.annotations_app_version";
/// How far back the first run looks.
const FIRST_RUN_DAYS: i64 = 90;
/// A version is a release when it reaches this share of a namespace's day (1 in 20).
const SHARE_DENOMINATOR: u64 = 20;
const DAY_MS: i64 = 86_400_000;
/// The task type of campaigns and its launch field.
const CAMPAIGN_TYPE: &str = "mkt";
const LAUNCH_FIELD: &str = "launch_date";
/// Campaigns are searched among the tasks changed this long ago or later.
const CAMPAIGN_LOOKBACK_DAYS: i64 = 365;

/// What one app-version run did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppVersionReport {
    /// Complete UTC days evaluated.
    pub days: u64,
    /// Annotations created.
    pub created: u64,
}

fn ts_ms(ms: i64) -> Result<Timestamp, AnalyticsError> {
    jiff::Timestamp::from_millisecond(ms)
        .map(Timestamp::from_jiff)
        .map_err(unavailable)
}

/// `YYYY-MM-DD HH:MM:SS.mmm`, UTC: the form of a `DateTime64(3)` parameter.
fn param_time(ms: i64) -> Result<String, AnalyticsError> {
    Ok(jiff::Timestamp::from_millisecond(ms)
        .map_err(unavailable)?
        .strftime("%Y-%m-%d %H:%M:%S%.3f")
        .to_string())
}

fn truncate(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// The release annotation of a version first seen at `first_ms` in `namespace`.
fn version_annotation(
    namespace: &str,
    version: &str,
    first_ms: i64,
) -> Result<AutoAnnotation, AnalyticsError> {
    Ok(AutoAnnotation {
        dedupe_key: truncate(&format!("app_version:{namespace}:{version}"), 300),
        kind: AnnotationKind::Release,
        origin: AnnotationOrigin::AppVersion,
        namespace: Some(truncate(namespace, 100)),
        at: ts_ms(first_ms)?,
        ends_at: None,
        scope: AnnotationScope::default(),
        reference: Some(truncate(version, 300)),
        label: truncate(&format!("{namespace} {version}"), 200),
        source_entity_id: None,
    })
}

impl Service {
    /// Evaluates the complete UTC days since the cursor (the first run looks 90 days back; the
    /// current day is never evaluated): for each day and namespace, a version that holds at least
    /// 5 % of the whole day's production events (no bots, no internal traffic, deduplicated by
    /// `uuid`) and has no annotation yet gets a `release` annotation at its first-seen time in the
    /// namespace. The cursor moves past each day once it was evaluated.
    ///
    /// # Errors
    /// A store or ClickHouse failure; the cursor stays where the last evaluated day left it.
    pub async fn run_app_versions(&self, cx: &Ctx) -> Result<AppVersionReport, AnalyticsError> {
        let mut report = AppVersionReport::default();
        let Some(ch) = &self.deps.clickhouse else {
            return Ok(report);
        };
        let Some(database) = ch.databases().get("analytics") else {
            tracing::warn!("no analytics database is registered; no app-version annotations");
            return Ok(report);
        };
        let now_ms = cx.now().as_jiff().as_millisecond();
        let today_ms = now_ms - now_ms.rem_euclid(DAY_MS);
        let cursor = {
            let mut tx = self.begin(cx).await?;
            read_cursor(&mut tx, VERSION_CURSOR_JOB).await?
        };
        let mut day_ms = cursor.map_or(today_ms - FIRST_RUN_DAYS * DAY_MS, |c| {
            let ms = c.as_jiff().as_millisecond();
            ms - ms.rem_euclid(DAY_MS)
        });
        while day_ms < today_ms {
            let created = self.evaluate_day(ch, database, day_ms).await?;
            report.created += created;
            report.days += 1;
            day_ms += DAY_MS;
            let mut tx = self.begin(cx).await?;
            write_cursor(&mut tx, VERSION_CURSOR_JOB, ts_ms(day_ms)?, cx.now()).await?;
            tx.commit().await.map_err(unavailable)?;
        }
        Ok(report)
    }

    async fn evaluate_day(
        &self,
        ch: &wrapt_clickhouse::ClickHouse,
        database: &str,
        day_ms: i64,
    ) -> Result<u64, AnalyticsError> {
        // The database name comes from the registry, the bounds are typed parameters.
        let shares_sql = format!(
            "SELECT namespace, app_version, count() AS n FROM (
                 SELECT uuid, namespace, app_version FROM `{database}`.events
                  WHERE timestamp >= {{day_from:DateTime64(3)}}
                    AND timestamp < {{day_to:DateTime64(3)}}
                    AND environment = 'production' AND is_bot = 0 AND is_internal = 0
                    AND namespace != ''
                  LIMIT 1 BY uuid)
              GROUP BY namespace, app_version ORDER BY namespace, app_version"
        );
        let rows: Vec<(String, String, u64)> = ch
            .client()
            .query_raw(&shares_sql)
            .param("day_from", param_time(day_ms)?)
            .param("day_to", param_time(day_ms + DAY_MS)?)
            .fetch_all::<(String, String, u64)>()
            .await
            .map_err(|e| unavailable(ch.map_error(&e)))?;
        let mut totals: BTreeMap<&str, u64> = BTreeMap::new();
        for (namespace, _, n) in &rows {
            *totals.entry(namespace).or_default() += n;
        }
        let mut created = 0;
        let sys = Ctx::system("analytics.annotations_app_version", self.deps.clock.clone());
        for (namespace, version, n) in &rows {
            if version.is_empty() || n * SHARE_DENOMINATOR < totals[namespace.as_str()] {
                continue;
            }
            let first_sql = format!(
                "SELECT toUnixTimestamp64Milli(min(timestamp)) FROM `{database}`.events
                  WHERE namespace = {{namespace:String}} AND app_version = {{version:String}}
                    AND environment = 'production' AND is_bot = 0 AND is_internal = 0"
            );
            let first: Vec<i64> = ch
                .client()
                .query_raw(&first_sql)
                .param("namespace", namespace.as_str())
                .param("version", version.as_str())
                .fetch_all::<i64>()
                .await
                .map_err(|e| unavailable(ch.map_error(&e)))?;
            let Some(first_ms) = first.first().copied() else {
                continue;
            };
            let annotation = version_annotation(namespace, version, first_ms)?;
            let mut tx = self.begin(&sys).await?;
            if self.insert_auto(&mut tx, &sys, annotation).await?.is_some() {
                tx.commit().await.map_err(unavailable)?;
                created += 1;
            }
        }
        Ok(created)
    }
}

// -- done tasks -------------------------------------------------------------------------------

fn has_release_label(task: &Task) -> bool {
    task.labels
        .iter()
        .any(|l| l.name.eq_ignore_ascii_case("release"))
}

/// The release annotation of a task that is done and carries a release signal: the label
/// `release`, a status cause that merged a pull request, or a code link in state `merged`.
pub(crate) fn task_annotation(
    task: &Task,
    merged_cause: bool,
    merged_link: bool,
) -> Option<AutoAnnotation> {
    if task.status != TaskStatus::Done || task.status_category != StatusCategory::Completed {
        return None;
    }
    let at = task.completed_at?;
    if !(has_release_label(task) || merged_cause || merged_link) {
        return None;
    }
    Some(AutoAnnotation {
        dedupe_key: format!("task:{}", task.id.as_uuid()),
        kind: AnnotationKind::Release,
        origin: AnnotationOrigin::Task,
        namespace: None,
        at,
        ends_at: None,
        scope: AnnotationScope::default(),
        reference: Some(task.key.clone()),
        label: truncate(task.title.trim(), 200),
        source_entity_id: Some(task.id.as_uuid()),
    })
}

/// Whether the task has a live code link in state `merged`.
async fn has_merged_link(
    tasks: &dyn TasksService,
    cx: &Ctx,
    key: &str,
) -> Result<bool, TasksError> {
    Ok(tasks
        .code_links(cx, key)
        .await?
        .iter()
        .any(|l| l.state == CodeLinkState::Merged))
}

impl Service {
    /// Applies one task event: reads the task as the system and, when it qualifies, inserts its
    /// release annotation in `tx`. `cause_merged` is true when the status event says a pull
    /// request merged. Returns whether an annotation was created.
    ///
    /// # Errors
    /// A Tasks or store failure (the caller retries).
    pub(crate) async fn apply_done_task(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        task: &Task,
        cause_merged: bool,
        merged_link: bool,
    ) -> Result<bool, AnalyticsError> {
        let Some(annotation) = task_annotation(task, cause_merged, merged_link) else {
            return Ok(false);
        };
        Ok(self.insert_auto(tx, cx, annotation).await?.is_some())
    }
}

/// Reads a task as the system: `None` when it is missing or deleted.
///
/// # Errors
/// Any Tasks failure other than not-found.
pub(crate) async fn read_task(
    tasks: &dyn TasksService,
    cx: &Ctx,
    reference: &str,
) -> Result<Option<(Task, bool)>, TasksError> {
    match tasks.get(cx, reference).await {
        Ok(task) => {
            let merged_link = if task.status == TaskStatus::Done {
                has_merged_link(tasks, cx, &task.key).await?
            } else {
                false
            };
            Ok(Some((task, merged_link)))
        }
        Err(TasksError::NotFound) => Ok(None),
        Err(other) => Err(other),
    }
}

// -- campaigns --------------------------------------------------------------------------------

/// Whether `reference` is a Campaigns key, `MC-` and a number (ADR-0069 as amended by ADR-0105:
/// the launch of a campaign writes its own source-bound annotation).
fn is_campaign_key(reference: &str) -> bool {
    reference
        .strip_prefix("MC-")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// The campaign annotation of a marketing task whose `launch_date` is `today` or earlier. A task
/// whose source reference is an `MC-` key belongs to a Campaigns campaign, which annotates its
/// own launch, so it gets none here (one annotation per campaign).
pub(crate) fn campaign_annotation(task: &Task, today: Date) -> Option<AutoAnnotation> {
    if task.type_key != CAMPAIGN_TYPE
        || matches!(task.status, TaskStatus::Canceled | TaskStatus::Suggested)
        || task
            .source
            .as_ref()
            .is_some_and(|s| is_campaign_key(&s.reference))
    {
        return None;
    }
    let launch: Date = task.custom.get(LAUNCH_FIELD)?.as_str()?.parse().ok()?;
    if launch > today {
        return None;
    }
    let at = launch
        .at(0, 0, 0, 0)
        .to_zoned(jiff::tz::TimeZone::UTC)
        .ok()?;
    Some(AutoAnnotation {
        dedupe_key: format!("campaign:{}", task.id.as_uuid()),
        kind: AnnotationKind::Campaign,
        origin: AnnotationOrigin::Campaign,
        namespace: None,
        at: Timestamp::from_jiff(at.timestamp()),
        ends_at: None,
        scope: AnnotationScope::default(),
        reference: Some(task.key.clone()),
        label: truncate(task.title.trim(), 200),
        source_entity_id: Some(task.id.as_uuid()),
    })
}

impl Service {
    /// Annotates the marketing tasks whose launch date is today or earlier. Tasks are found
    /// through `TasksService::changed_since` (the newest 200 changed within a year) and read
    /// whole as the system; the date is checked here because the Tasks contract has no list by
    /// type and custom field.
    ///
    /// # Errors
    /// A Tasks or store failure.
    pub async fn run_campaigns(
        &self,
        cx: &Ctx,
        tasks: &dyn TasksService,
    ) -> Result<u64, AnalyticsError> {
        let now = cx.now();
        let today = now.as_jiff().to_zoned(jiff::tz::TimeZone::UTC).date();
        let since = now
            .as_jiff()
            .checked_sub(jiff::SignedDuration::from_hours(
                24 * CAMPAIGN_LOOKBACK_DAYS,
            ))
            .map_err(unavailable)?;
        let sys = Ctx::system("analytics.annotations_campaigns", self.deps.clock.clone());
        let changed = tasks
            .changed_since(
                &sys,
                ChangedSince {
                    since: Timestamp::from_jiff(since),
                    limit: 200,
                },
            )
            .await
            .map_err(unavailable)?;
        let mut created = 0;
        let mut seen: std::collections::HashSet<Uuid> = std::collections::HashSet::new();
        for change in changed {
            let task = match tasks.get(&sys, &change.key).await {
                Ok(task) => task,
                Err(TasksError::NotFound) => continue,
                Err(other) => return Err(unavailable(other)),
            };
            if !seen.insert(task.id.as_uuid()) {
                continue;
            }
            let Some(annotation) = campaign_annotation(&task, today) else {
                continue;
            };
            let mut tx = self.begin(&sys).await?;
            if self.insert_auto(&mut tx, &sys, annotation).await?.is_some() {
                tx.commit().await.map_err(unavailable)?;
                created += 1;
            }
        }
        Ok(created)
    }

    /// Whether the module is on (the kill switch also silences the sources).
    pub(crate) fn on(&self, cx: &Ctx) -> bool {
        self.deps.settings.is_on(&ENABLED, cx.principal())
    }
}

#[cfg(test)]
mod campaign_key_tests {
    use super::is_campaign_key;

    #[test]
    fn only_an_mc_key_is_a_campaign_source() {
        assert!(is_campaign_key("MC-1"));
        assert!(is_campaign_key("MC-4021"));
        for other in ["MC-", "MC-x", "mc-1", "T-1", "MC-1a", "N-5", "", " MC-1"] {
            assert!(!is_campaign_key(other), "{other}");
        }
    }
}
