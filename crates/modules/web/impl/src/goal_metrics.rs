//! Goal metrics (plan DT5 B4, reviews M4 and M7): `web.goal_metrics_sync` gives every
//! non-archived goal two draft catalog metrics, "<goal> per visitor" and "<goal> per session",
//! and keeps them in step with the goal.
//!
//! The reconciler runs as `Ctx::system("web.goal_metrics", ..)`, never as the user or agent
//! whose edit triggered it, so DT4's refusal of agent catalog writes holds and the catalog
//! metric is owned by the goal's creator (`spec.owner`).
//!
//! Definitions (C3, ADR-0065): both are `ratio` metrics. The numerator counts distinct units
//! (`unique`) of the goal's resolved event match (a path goal is `$pageview` with a `path`
//! filter, a virtual-event goal uses that virtual event's current rules); the denominator counts
//! the same unit over `$pageview`. The unit is `visitor` or `session`, so "per visitor" is the
//! share of visitors who reached the goal and "per session" the share of sessions that did.
//! Both are filtered to the property (`property eq <slug>`) and leave internal traffic out, as
//! DT4's initial web metrics do. C3 has a `session` unit, so no workaround is needed.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use uuid::Uuid;
use wrapt_analytics_api::{
    AnalyticsError, CatalogService, CreateMetric, Direction, EventMatch, EventSelector, Filter,
    FilterOp, Grain, ListMetrics, MatchOp, Measure, MeasureKind, MetricFormat, MetricSource,
    MetricSpec, MetricType, MetricUnit, NewMetricVersion, Property,
};
use wrapt_core::time::Clock;
use wrapt_core::{Ctx, Version};
use wrapt_db::Tx;
use wrapt_events::{ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError};
use wrapt_jobs::{
    JobCtx, JobDraft, JobError, JobHandler, JobSpec, LateJobs, Misfire, Overlap, StaticSchedule,
};
use wrapt_web_api::events::{GOAL_ARCHIVED, GOAL_CREATED, GOAL_UPDATED, GoalEventV1};
use wrapt_web_api::{Goal, WebError};

use crate::service::{WebDeps, directory_error, unavailable};
use crate::{ENABLED, SCHEMA};

/// The job kind.
pub const GOAL_METRICS_KIND: &str = "web.goal_metrics_sync";
/// The consumer of the goal events.
pub const GOAL_METRICS_CONSUMER: &str = "web.goal_metrics";
/// The longest metric slug C3 accepts (`^[a-z][a-z0-9_]{1,63}$`).
const MAX_SLUG: usize = 64;
/// How long the job waits before it looks again while a module is switched off.
const IDLE: Duration = Duration::from_secs(5 * 60);

/// The unit a goal metric counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GoalMetricUnit {
    /// Visitors who reached the goal.
    Visitor,
    /// Sessions that reached the goal.
    Session,
}

impl GoalMetricUnit {
    /// Both units, in the order the sync handles them.
    pub const ALL: [Self; 2] = [Self::Visitor, Self::Session];

    /// The stored and slug text.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Visitor => "visitor",
            Self::Session => "session",
        }
    }

    const fn metric_unit(self) -> MetricUnit {
        match self {
            Self::Visitor => MetricUnit::Visitor,
            Self::Session => MetricUnit::Session,
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// The deterministic catalog slug of a goal's metric: `web_<property>_<goal>_per_<unit>`.
///
/// Property slugs may hold `-` and are up to 63 characters, goal slugs up to 64, while a metric
/// slug is `^[a-z][a-z0-9_]{1,63}$`. When the plain form is a valid slug it is used as it is
/// (property slugs hold no `_`, so it is unambiguous). Otherwise `-` becomes `_`, the text is cut
/// to 55 characters and `_` plus the first eight hex digits of the SHA-256 of
/// `property NUL goal NUL unit` are appended, so two goals never share a slug.
#[must_use]
pub fn goal_metric_slug(property: &str, goal: &str, unit: GoalMetricUnit) -> String {
    let plain = format!("web_{property}_{goal}_per_{}", unit.as_str());
    if !property.contains('-') && plain.len() <= MAX_SLUG {
        return plain;
    }
    let digest = Sha256::digest(format!("{property}\0{goal}\0{}", unit.as_str()).as_bytes());
    let tag = hex(&digest)[..8].to_owned();
    let base: String = format!("web_{}_{goal}", property.replace('-', "_"))
        .chars()
        .take(MAX_SLUG - 9)
        .collect();
    format!("{base}_{tag}")
}

fn write_canonical(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (i, key) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(key.clone()).to_string());
                out.push(':');
                write_canonical(&map[key], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

/// SHA-256, lower-case hex, of the canonical JSON (object keys sorted) of `value`.
fn hash_json(value: &Value) -> String {
    let mut text = String::new();
    write_canonical(value, &mut text);
    hex(&Sha256::digest(text.as_bytes()))
}

/// The stable hash of a goal's resolved event match; a change means a new metric version.
#[must_use]
pub fn match_hash(matches: &EventMatch) -> String {
    hash_json(&serde_json::to_value(matches).unwrap_or(Value::Null))
}

pub(crate) const fn filter_op(op: MatchOp) -> FilterOp {
    match op {
        MatchOp::Eq => FilterOp::Eq,
        MatchOp::Neq => FilterOp::Neq,
        MatchOp::Contains => FilterOp::Contains,
        MatchOp::NotContains => FilterOp::NotContains,
        MatchOp::StartsWith => FilterOp::StartsWith,
    }
}

fn filter(field: &str, op: FilterOp, value: Value) -> Filter {
    Filter {
        field: field.to_owned(),
        op,
        value: Some(value),
    }
}

/// The catalog definition of a goal's metric.
#[must_use]
pub fn goal_metric_spec(
    property: &str,
    namespace: &str,
    goal: &Goal,
    owner: Uuid,
    unit: GoalMetricUnit,
) -> MetricSpec {
    let matches = &goal.matches;
    let measure = |event: &str, filters: Vec<Filter>| Measure {
        kind: MeasureKind::Unique,
        event: EventSelector::Name(event.to_owned()),
        property: None,
        filters,
    };
    let numerator_filters = matches
        .filters
        .iter()
        .map(|f| filter(&f.field, filter_op(f.op), Value::String(f.value.clone())))
        .collect();
    let (noun, share) = match unit {
        GoalMetricUnit::Visitor => ("visitors", "visitor"),
        GoalMetricUnit::Session => ("sessions", "session"),
    };
    MetricSpec {
        slug: goal_metric_slug(property, &goal.slug, unit),
        name: format!("{} per {share}", goal.name),
        description: format!(
            "Share of {noun} that reached the goal \"{}\" ({}) of the property {property}, \
             over {noun} with a pageview. Made and kept in step by the web module; change the \
             goal, not this metric.",
            goal.name, goal.slug
        ),
        source: MetricSource::Web,
        namespace: namespace.to_owned(),
        metric_type: MetricType::Ratio,
        unit: unit.metric_unit(),
        event: None,
        property: None,
        fact: None,
        numerator: Some(measure(&matches.event, numerator_filters)),
        denominator: Some(measure("$pageview", Vec::new())),
        population: None,
        outcome: None,
        window: None,
        filters: vec![
            filter("property", FilterOp::Eq, Value::String(property.to_owned())),
            filter("is_internal", FilterOp::Eq, Value::Bool(false)),
        ],
        grain: Grain::Day,
        format: MetricFormat::Percent,
        direction: Direction::Increase,
        experiment: None,
        owner: Some(owner.to_string()),
        tags: vec!["web".to_owned(), "goal".to_owned()],
    }
}

/// What one sync run did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SyncReport {
    /// Metrics created as drafts.
    pub created: u32,
    /// Metrics that existed without a mapping and were adopted.
    pub adopted: u32,
    /// New metric versions made because the goal's match changed.
    pub versioned: u32,
    /// Goal and unit pairs that needed nothing.
    pub unchanged: u32,
}

impl SyncReport {
    fn add(&mut self, other: Self) {
        self.created += other.created;
        self.adopted += other.adopted;
        self.versioned += other.versioned;
        self.unchanged += other.unchanged;
    }
}

fn catalog_error(error: AnalyticsError) -> WebError {
    match error {
        AnalyticsError::Disabled => WebError::AnalyticsUnavailable,
        other => unavailable(other),
    }
}

struct Mapping {
    key: String,
    hash: String,
}

/// Runs the reconciler for one property, or for all of them, as the module's system principal.
///
/// Per non-archived goal and unit: nothing when the mapping's hash equals the goal's; a new
/// metric version when it differs; a mapping for a metric that exists by its deterministic slug
/// without one (an interrupted earlier run); a new draft metric otherwise. Archived goals are not
/// visited and keep their metrics and mappings.
///
/// # Errors
/// `Disabled` while a module is off, or a store or catalog failure; a rerun picks up where this
/// one stopped.
pub async fn sync_goal_metrics(
    deps: &WebDeps,
    clock: Arc<dyn Clock>,
    property: Option<&str>,
) -> Result<SyncReport, WebError> {
    let cx = Ctx::system("web.goal_metrics", clock);
    if !deps.settings.is_on(&ENABLED, cx.principal()) {
        return Err(WebError::Disabled);
    }
    let properties = match property {
        Some(slug) => match deps.properties.property(&cx, slug).await {
            Ok(p) => vec![p],
            Err(AnalyticsError::NotFound) => return Ok(SyncReport::default()),
            Err(e) => return Err(directory_error(e)),
        },
        None => deps
            .properties
            .properties(&cx)
            .await
            .map_err(directory_error)?,
    };
    let mut report = SyncReport::default();
    for p in &properties {
        report.add(sync_property(deps, &cx, p).await?);
    }
    Ok(report)
}

async fn sync_property(deps: &WebDeps, cx: &Ctx, prop: &Property) -> Result<SyncReport, WebError> {
    let id = i16::try_from(prop.id).map_err(unavailable)?;
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    let goals = crate::goals::live_goals(&mut tx, id).await?;
    let ids: Vec<Uuid> = goals.iter().map(|(id, _)| *id).collect();
    let rows = sqlx::query(
        "SELECT goal_id, unit, metric_key, match_hash FROM web.goal_metric WHERE goal_id = ANY($1)",
    )
    .bind(&ids)
    .fetch_all(&mut *tx)
    .await
    .map_err(unavailable)?;
    drop(tx);
    let mut mappings = std::collections::HashMap::new();
    for row in &rows {
        let goal: Uuid = row.try_get("goal_id").map_err(unavailable)?;
        let unit: String = row.try_get("unit").map_err(unavailable)?;
        mappings.insert(
            (goal, unit),
            Mapping {
                key: row.try_get("metric_key").map_err(unavailable)?,
                hash: row.try_get("match_hash").map_err(unavailable)?,
            },
        );
    }
    let mut report = SyncReport::default();
    for (goal_id, goal) in &goals {
        for unit in GoalMetricUnit::ALL {
            let mapping = mappings.get(&(*goal_id, unit.as_str().to_owned()));
            let step = sync_one(deps, cx, prop, *goal_id, goal, unit, mapping).await?;
            report.add(step);
        }
    }
    Ok(report)
}

async fn sync_one(
    deps: &WebDeps,
    cx: &Ctx,
    prop: &Property,
    goal_id: Uuid,
    goal: &Goal,
    unit: GoalMetricUnit,
    mapping: Option<&Mapping>,
) -> Result<SyncReport, WebError> {
    // The catalog writes and the mapping sit inside the purge fence (PL7): a purge waits for this
    // call, and a call that starts after the fence was set writes nothing.
    let Some(fence) = crate::fence::hold(&deps.db, cx).await? else {
        return Err(WebError::Disabled);
    };
    let report = {
        // The mapping is written in the held transaction: no second connection from the pool.
        let mut tx = fence.lock().await;
        sync_in(deps, cx, prop, goal_id, goal, unit, mapping, &mut tx).await?
    };
    fence.commit().await?;
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
async fn sync_in(
    deps: &WebDeps,
    cx: &Ctx,
    prop: &Property,
    goal_id: Uuid,
    goal: &Goal,
    unit: GoalMetricUnit,
    mapping: Option<&Mapping>,
    tx: &mut Tx,
) -> Result<SyncReport, WebError> {
    let hash = match_hash(&goal.matches);
    let spec = goal_metric_spec(&prop.slug, &prop.namespace, goal, goal.created_by, unit);
    let catalog = deps.catalog.as_ref();
    let mut report = SyncReport::default();
    if let Some(m) = mapping {
        if m.hash == hash {
            report.unchanged = 1;
            return Ok(report);
        }
        let Some(version) = bump(catalog, cx, &m.key, &spec).await? else {
            return Ok(report);
        };
        store(tx, cx, goal_id, unit, &m.key, version, &hash, true).await?;
        report.versioned = 1;
        return Ok(report);
    }
    let found = catalog
        .list(
            cx,
            ListMetrics {
                q: Some(spec.slug.clone()),
                namespace: Some(spec.namespace.clone()),
                limit: Some(100),
                ..ListMetrics::default()
            },
        )
        .await
        .map_err(catalog_error)?
        .items
        .into_iter()
        .find(|m| m.slug == spec.slug);
    if let Some(existing) = found {
        // An interrupted earlier run made the metric but not the mapping: adopt it, at the
        // version that matches the goal as it is now.
        let Some(version) = bump(catalog, cx, &existing.key, &spec).await? else {
            return Ok(report);
        };
        store(tx, cx, goal_id, unit, &existing.key, version, &hash, false).await?;
        report.adopted = 1;
        return Ok(report);
    }
    let made = catalog
        .create(
            cx,
            CreateMetric {
                spec: Some(spec),
                yaml: None,
            },
        )
        .await
        .map_err(catalog_error)?;
    store(
        tx,
        cx,
        goal_id,
        unit,
        &made.key,
        i64::from(made.current_version),
        &hash,
        false,
    )
    .await?;
    report.created = 1;
    Ok(report)
}

/// Brings the metric to `spec`: a new version when the computation differs, nothing when it is
/// the same. Returns the metric's current version, or `None` when the catalog refuses new
/// versions (a deprecated metric), which is left alone.
async fn bump(
    catalog: &dyn CatalogService,
    cx: &Ctx,
    key: &str,
    spec: &MetricSpec,
) -> Result<Option<i64>, WebError> {
    let view = catalog.get(cx, key).await.map_err(catalog_error)?;
    if view.spec.computation_hash() == spec.computation_hash() {
        return Ok(Some(i64::from(view.current_version)));
    }
    let expected: Version = view.version;
    match catalog
        .new_version(
            cx,
            key,
            NewMetricVersion {
                spec: Some(spec.clone()),
                yaml: None,
            },
            expected,
        )
        .await
    {
        Ok(v) => Ok(Some(i64::from(v.current_version))),
        Err(AnalyticsError::NoComputationChange) => Ok(Some(i64::from(view.current_version))),
        Err(AnalyticsError::Conflict(reason)) => {
            tracing::warn!(%key, %reason, "a goal metric takes no new version; left as it is");
            Ok(None)
        }
        Err(e) => Err(catalog_error(e)),
    }
}

#[allow(clippy::too_many_arguments)]
async fn store(
    tx: &mut Tx,
    cx: &Ctx,
    goal_id: Uuid,
    unit: GoalMetricUnit,
    key: &str,
    version: i64,
    hash: &str,
    update: bool,
) -> Result<(), WebError> {
    let now = cx.now();
    let sql = if update {
        "UPDATE web.goal_metric SET metric_version = $4, match_hash = $5, updated_at = $6 \
         WHERE goal_id = $1 AND unit = $2 AND metric_key = $3"
    } else {
        "INSERT INTO web.goal_metric (goal_id, unit, metric_key, metric_version, match_hash, \
         created_at, updated_at) VALUES ($1, $2, $3, $4, $5, $6, $6) \
         ON CONFLICT (goal_id, unit) DO NOTHING"
    };
    sqlx::query(sql)
        .bind(goal_id)
        .bind(unit.as_str())
        .bind(key)
        .bind(version)
        .bind(hash)
        .bind(now)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
    Ok(())
}

// ---------------------------------------------------------------- the job and the consumer

#[derive(Debug, Default, Serialize, Deserialize)]
struct Args {
    /// The property's slug; all properties when absent.
    #[serde(default)]
    property: Option<String>,
}

/// The jobs handle, filled by a job factory once the platform is composed.
pub type JobsSlot = Arc<OnceLock<LateJobs>>;

/// The ordering key of the sync jobs of one property: the event-triggered jobs and the nightly
/// fan-out share it, so the jobs platform runs one sync of a property at a time (snapshot,
/// catalog write and mapping write complete before the next begins).
fn ordering_key(property: &str) -> String {
    format!("web-goal-metrics:{property}")
}

struct Sync(WebDeps, JobsSlot);

impl Sync {
    /// The nightly run: one ordered job per property instead of an inline loop that would run
    /// beside the event-triggered jobs. A retry of this job joins the per-property jobs it
    /// queued before (same unique key).
    async fn fan_out(&self, job: &JobCtx) -> Result<(), JobError> {
        let retry = |_: &dyn std::fmt::Display| {
            JobError::retryable("the goal metrics sync could not be queued; see the log")
        };
        let cx = Ctx::system("web.goal_metrics", job.cx().clock().clone());
        if !self.0.settings.is_on(&ENABLED, cx.principal()) {
            return Err(JobError::Snooze(IDLE));
        }
        let properties = self
            .0
            .properties
            .properties(&cx)
            .await
            .map_err(|e| retry(&e))?;
        let jobs = self
            .1
            .get()
            .and_then(LateJobs::get)
            .ok_or_else(|| JobError::retryable("the jobs registry is not bound yet"))?;
        let mut tx = Tx::begin(&self.0.db, SCHEMA, &cx)
            .await
            .map_err(|e| retry(&e))?;
        if crate::fence::is_set(&mut tx).await.map_err(|e| retry(&e))? {
            return Err(JobError::Snooze(IDLE));
        }
        for property in &properties {
            jobs.enqueue(
                &mut tx,
                JobDraft::new(
                    GOAL_METRICS_KIND,
                    &Args {
                        property: Some(property.slug.clone()),
                    },
                )
                .unique_key(&format!(
                    "web-goal-metrics-nightly:{}:{}",
                    job.job_id(),
                    property.slug
                ))
                .ordering_key(&ordering_key(&property.slug)),
            )
            .await
            .map_err(|e| retry(&e))?;
        }
        tx.commit().await.map_err(|e| retry(&e))?;
        tracing::info!(properties = properties.len(), "goal metrics syncs queued");
        Ok(())
    }
}

impl JobHandler for Sync {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: Args = job.args()?;
            let Some(property) = args.property else {
                return self.fan_out(job).await;
            };
            match sync_goal_metrics(&self.0, job.cx().clock().clone(), Some(&property)).await {
                Ok(report) => {
                    tracing::info!(?report, "goal metrics synced");
                    Ok(())
                }
                Err(WebError::Disabled | WebError::AnalyticsUnavailable) => {
                    Err(JobError::Snooze(IDLE))
                }
                Err(_) => Err(JobError::retryable(
                    "the goal metrics sync failed; see the log",
                )),
            }
        })
    }
}

/// `web.goal_metrics_sync`: the maintenance queue, up to five attempts. Arguments:
/// `{"property": "<slug>"}`, or `{}` to queue one such job for every property.
#[must_use]
pub fn goal_metrics_job(deps: WebDeps, jobs: JobsSlot) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: GOAL_METRICS_KIND,
            queue: "maintenance",
            max_attempts: 5,
            timeout: Duration::from_secs(10 * 60),
            critical: false,
        },
        Arc::new(Sync(deps, jobs)),
    )
}

/// The nightly run for every property: `40 3 * * *` UTC (repairs anything the events missed).
#[must_use]
pub fn goal_metrics_schedule() -> StaticSchedule {
    StaticSchedule {
        name: GOAL_METRICS_KIND,
        cron: "40 3 * * *",
        timezone: "UTC",
        kind: GOAL_METRICS_KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}

struct Enqueue(JobsSlot);

impl EventHandler for Enqueue {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if !event.known {
                return Err(HandlerError::unsupported(
                    "the goal event version is unknown",
                ));
            }
            let payload: GoalEventV1 = serde_json::from_value(event.payload.clone())
                .map_err(|_| HandlerError::permanent("the goal event payload cannot be read"))?;
            let jobs = self
                .0
                .get()
                .and_then(LateJobs::get)
                .ok_or_else(|| HandlerError::retryable("the jobs registry is not bound yet"))?;
            let retry = |_: &dyn std::fmt::Display| {
                HandlerError::retryable("the goal metrics job could not be queued")
            };
            let mut tx = Tx::begin(cx.db(), SCHEMA, cx.ctx())
                .await
                .map_err(|e| retry(&e))?;
            // A purge in progress: the event is acknowledged and queues nothing.
            if crate::fence::is_set(&mut tx).await.map_err(|e| retry(&e))? {
                return Ok(());
            }
            // One job per event (a redelivery joins the pending one); jobs of one property run
            // one at a time so two runs never race to create the same metric.
            jobs.enqueue(
                &mut tx,
                JobDraft::new(
                    GOAL_METRICS_KIND,
                    &Args {
                        property: Some(payload.property.clone()),
                    },
                )
                .unique_key(&format!("web-goal-metrics:{}", event.id))
                .ordering_key(&ordering_key(&payload.property)),
            )
            .await
            .map_err(|e| retry(&e))?;
            tx.commit().await.map_err(|e| retry(&e))?;
            Ok(())
        })
    }
}

/// The consumer of `web.goal.created|updated|archived` that queues a sync of the goal's property.
/// A virtual event edit that changes a goal's match emits `web.goal.updated` for that goal, so
/// it needs no consumer of its own.
#[must_use]
pub fn goal_metrics_consumer(slot: JobsSlot) -> ConsumerSpec {
    ConsumerSpec::new(
        GOAL_METRICS_CONSUMER,
        EventFilter::Types(vec![GOAL_CREATED, GOAL_UPDATED, GOAL_ARCHIVED]),
        Arc::new(Enqueue(slot)),
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use wrapt_analytics_api::MatchFilter;

    use super::*;

    #[test]
    fn plain_slugs_follow_the_documented_shape() {
        assert_eq!(
            goal_metric_slug("shop", "signup", GoalMetricUnit::Visitor),
            "web_shop_signup_per_visitor"
        );
        assert_eq!(
            goal_metric_slug("shop", "signup", GoalMetricUnit::Session),
            "web_shop_signup_per_session"
        );
    }

    fn valid(slug: &str) -> bool {
        let b = slug.as_bytes();
        (2..=64).contains(&b.len())
            && b[0].is_ascii_lowercase()
            && b.iter()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
    }

    #[test]
    fn hyphenated_or_long_slugs_are_normalised_and_stay_distinct() {
        let a = goal_metric_slug("my-shop", "x_y", GoalMetricUnit::Visitor);
        let b = goal_metric_slug("my", "shop_x_y", GoalMetricUnit::Visitor);
        assert!(valid(&a) && valid(&b), "{a} {b}");
        assert_ne!(a, b, "web_my_shop_x_y would collide without the hash");
        assert!(a.starts_with("web_my_shop_x_y_"), "{a}");
        assert_eq!(
            a,
            goal_metric_slug("my-shop", "x_y", GoalMetricUnit::Visitor)
        );
        let long_goal = "g".repeat(64);
        let property = "a-very-long-property-slug";
        let long = goal_metric_slug(property, &long_goal, GoalMetricUnit::Session);
        assert!(valid(&long), "{long}");
        assert_ne!(
            long,
            goal_metric_slug(property, &long_goal, GoalMetricUnit::Visitor)
        );
        let long2 = goal_metric_slug(&"p".repeat(60), &long_goal, GoalMetricUnit::Visitor);
        assert!(valid(&long2), "{long2}");
    }

    fn filter(field: &str, value: &str) -> MatchFilter {
        MatchFilter {
            field: field.to_owned(),
            op: MatchOp::Eq,
            value: value.to_owned(),
        }
    }

    #[test]
    fn the_match_hash_is_stable_and_sensitive() {
        let m = EventMatch {
            event: "$pageview".to_owned(),
            filters: vec![filter("path", "/pricing")],
        };
        let h = match_hash(&m);
        assert_eq!(h.len(), 64);
        assert!(h.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(h, match_hash(&m.clone()));
        let other = EventMatch {
            event: "$pageview".to_owned(),
            filters: vec![filter("path", "/pricing2")],
        };
        assert_ne!(h, match_hash(&other));
        let none = EventMatch {
            event: "$pageview".to_owned(),
            filters: vec![],
        };
        assert_ne!(h, match_hash(&none));
    }

    #[test]
    fn the_canonical_json_ignores_key_order() {
        let a = serde_json::json!({"event": "e", "filters": [{"field": "path", "op": "eq", "value": "/"}]});
        let b: serde_json::Value = serde_json::from_str(
            r#"{"filters":[{"value":"/","op":"eq","field":"path"}],"event":"e"}"#,
        )
        .unwrap();
        assert_eq!(hash_json(&a), hash_json(&b));
        assert_ne!(
            hash_json(&a),
            hash_json(&serde_json::json!({"event": "e", "filters": []}))
        );
    }
}
