//! The root-owned A/B tests adapter (module author guide §1, DT10 D1): the ClickHouse schema, the
//! exposure reader over `experiments.exposures_first` (D14) and the metric source over C3 (D13).

use std::sync::{Arc, LazyLock, OnceLock};

use async_trait::async_trait;
use bytes::Bytes;
use wrapt_ab::{
    AbDeps, AbPrivacy, ArmStats, ArmSums, Baseline, Capping, CovStats, DailyUnits, ExpandedKeys,
    ExposureCounts, ExposureReader, ExposureRow, ExposureSpec, ExposureSubjects, MetricInfo,
    MetricSource, PayloadStore, PropertyDirectory, PropertyInfo, QueryParam, QueryValue,
    RatioCovStats, RatioStats, SubjectExpander, SubjectKeys, UnitSelector, UnitValuesSql,
    UnitWindow,
};
use wrapt_ab_api::{AbError, ExperimentUnit, MetricDirection};
use wrapt_ab_clickhouse::SCHEMA;
use wrapt_analytics::compile::{Compiled, exec_rows};
use wrapt_analytics_api::{
    AnalyticsError, CatalogService, ExposureSource, ExposureWindow, Grain, MetricQueryRequest,
    MetricRef, MetricType, QueryService, SqlParam, SqlValue, TimeRange, UnitType, Window,
    WindowFrom,
};
use wrapt_clickhouse::ClickHouse;
use wrapt_clickhouse::migrate::{Migration, SchemaSpec};
use wrapt_core::{Ctx, FieldError, Timestamp};

use crate::plugin_gate::PluginGate;
use crate::{AppBuilder, Platform, ServerExtension};

/// The module namespace of the A/B plugin, as the plugin gate knows it.
const AB: &str = wrapt_ab_api::MODULE;

/// The rollout gate's view of A/B: complete, with no unscoped rows, while the plugin is not
/// enabled (it holds no rows then that the gate could wait for).
struct GatedAdoption {
    ab: Arc<dyn wrapt_projects_api::ModuleAdoption>,
    gate: Arc<OnceLock<PluginGate>>,
}

impl GatedAdoption {
    fn off(&self) -> bool {
        self.gate.get().is_some_and(|g| !g.module_enabled(AB))
    }
}

#[async_trait]
impl wrapt_projects_api::ModuleAdoption for GatedAdoption {
    fn module(&self) -> &str {
        self.ab.module()
    }

    async fn project_adopted(&self) -> Result<bool, String> {
        if self.off() {
            return Ok(true);
        }
        self.ab.project_adopted().await
    }

    async fn count_unscoped(&self) -> Result<i64, String> {
        if self.off() {
            return Ok(0);
        }
        self.ab.count_unscoped().await
    }
}

/// Wraps A/B's adoption report; `gate` is filled by a job factory once the platform exists.
pub fn gated_adoption(
    ab: Arc<dyn wrapt_projects_api::ModuleAdoption>,
    gate: Arc<OnceLock<PluginGate>>,
) -> Arc<dyn wrapt_projects_api::ModuleAdoption> {
    Arc::new(GatedAdoption { ab, gate })
}

/// The analytics properties as the A/B tests module reads them (plan A4): the registry is not
/// secret and an experiment only names a property, so the read runs as the platform, not as
/// the caller (reading properties is an analytics admin action).
struct AnalyticsProperties {
    service: wrapt_analytics::Service,
    clock: Arc<dyn wrapt_core::time::Clock>,
}

#[async_trait]
impl PropertyDirectory for AnalyticsProperties {
    async fn get(&self, _: &Ctx, slug_or_id: &str) -> Result<Option<PropertyInfo>, AbError> {
        let cx = Ctx::system("ab.properties", self.clock.clone());
        let found = match slug_or_id.parse::<u16>() {
            Ok(id) => self
                .service
                .list(&cx)
                .await
                .map(|l| l.items.into_iter().find(|p| p.id == id)),
            Err(_) => match self.service.get(&cx, slug_or_id).await {
                Ok(p) => Ok(Some(p)),
                Err(AnalyticsError::NotFound) => Ok(None),
                Err(e) => Err(e),
            },
        };
        match found {
            // Analytics is not enabled (PL7): no property resolves; the experiment keeps its
            // stored reference.
            Err(AnalyticsError::Disabled) => Ok(None),
            Ok(p) => Ok(p.map(|p| PropertyInfo {
                id: i64::from(p.id),
                slug: p.slug,
                name: p.name,
                namespace: p.namespace,
                project_id: p.project_id,
            })),
            Err(e) => {
                tracing::error!(error = %e, "analytics property read failed");
                Err(AbError::Unavailable)
            }
        }
    }
}

/// The flags payloads over the object store, on the bucket `<bucket_prefix>-flags` (plan D11). In
/// development with `create_buckets` the bucket is ensured before the first write (once per
/// process; a failure is retried by the next write, so the publication job retries too).
struct FilesPayloadStore {
    store: Arc<dyn wrapt_files::ObjectStore>,
    bucket: String,
    setup: Option<wrapt_files::BucketSetup>,
    ready: tokio::sync::OnceCell<()>,
}

#[async_trait]
impl PayloadStore for FilesPayloadStore {
    async fn put(&self, key: &str, body: Bytes, cache_control: &str) -> Result<(), AbError> {
        if let Some(setup) = &self.setup {
            self.ready
                .get_or_try_init(|| async {
                    match tokio::time::timeout(
                        crate::wiring::BUCKET_SETUP_TIMEOUT,
                        self.store.ensure_bucket(&self.bucket, setup),
                    )
                    .await
                    {
                        Ok(Ok(())) => Ok(()),
                        Ok(Err(e)) => Err(e.to_string()),
                        Err(_) => Err("the bucket setup timed out".to_owned()),
                    }
                })
                .await
                .map_err(|reason| {
                    tracing::warn!(%reason, "the flags bucket could not be set up");
                    AbError::Unavailable
                })?;
        }
        self.store
            .put_object_with_cache_control(
                &self.bucket,
                key,
                "application/json",
                cache_control,
                body.to_vec(),
            )
            .await
            .map_err(|e| {
                tracing::warn!(error = %e, "a flags payload could not be written");
                AbError::Unavailable
            })
    }
}

fn payload_store(p: &Platform) -> Arc<dyn PayloadStore> {
    // Registered whatever the provisioning says: the move's inventory (OV4f D4).
    p.files
        .inventory
        .register(&crate::relocation::storage::bucket_name(
            &p.files.config.bucket_prefix,
            crate::relocation::storage::suffix::FLAGS,
        ));
    if !p.files.store.is_available() {
        return <dyn PayloadStore>::unavailable();
    }
    let prepare = p
        .files
        .config
        .provisions_buckets(crate::config::provisions_buckets_in(&p.env_name));
    Arc::new(FilesPayloadStore {
        store: p.files.store.clone(),
        bucket: crate::relocation::storage::bucket_name(
            &p.files.config.bucket_prefix,
            crate::relocation::storage::suffix::FLAGS,
        ),
        setup: prepare.then(|| wrapt_files::BucketSetup {
            cors_origin: p.http.app_origin.clone(),
            abort_incomplete_after_days: 7,
            staging_expire_after_days: 1,
        }),
        ready: tokio::sync::OnceCell::new(),
    })
}

/// What the A/B purge deletes outside Postgres (PL7): the first-exposure view and table in
/// ClickHouse, and the flag payload objects in the object store.
struct AbExternal {
    clickhouse: Option<ClickHouse>,
    store: Arc<dyn wrapt_files::ObjectStore>,
    bucket: String,
}

/// The `CREATE MATERIALIZED VIEW` statement of the exposure migration, placeholders filled in:
/// restoring the view after a purge reuses the migration's own SQL (no backfill, no INSERT).
fn exposure_view_sql(ch: &ClickHouse) -> Result<String, String> {
    let db = |logical: &str| ch.databases().get(logical).unwrap_or(logical).to_owned();
    let migration = SCHEMA
        .migrations
        .iter()
        .find_map(|m| {
            m.sql
                .find("CREATE MATERIALIZED VIEW")
                .map(|at| &m.sql[at..])
        })
        .ok_or("the exposure view migration is missing")?;
    let end = migration
        .find(';')
        .ok_or("the exposure view statement is unterminated")?;
    Ok(migration[..end]
        .replace("${experiments}", &format!("`{}`", db("experiments")))
        .replace("${analytics}", &format!("`{}`", db("analytics"))))
}

/// Restores the first-exposure view when ClickHouse is configured (idempotent, no backfill). Used
/// by the enable step: a purge that failed after the drop must not leave new exposures unseen.
async fn restore_exposure_view(ch: &ClickHouse) -> Result<(), String> {
    let sql = exposure_view_sql(ch)?;
    ch.client()
        .query_raw(&sql)
        .execute()
        .await
        .map_err(|e| ch.map_error(&e).to_string())
}

#[async_trait]
impl wrapt_ab::AbExternalPurge for AbExternal {
    fn clickhouse_configured(&self) -> bool {
        self.clickhouse.is_some()
    }

    async fn purge_clickhouse(&self) -> Result<(), wrapt_plugins_api::PurgeFailure> {
        let Some(ch) = self.clickhouse.as_ref() else {
            return Ok(());
        };
        let failure = |e: &dyn std::fmt::Display| {
            tracing::warn!(error = %e, "the A/B ClickHouse purge failed");
            wrapt_plugins_api::PurgeFailure("clickhouse did not answer".to_owned())
        };
        let database = ch
            .databases()
            .get("experiments")
            .unwrap_or("experiments")
            .to_owned();
        for sql in [
            format!("DROP VIEW IF EXISTS `{database}`.`exposures_first_mv`"),
            format!("TRUNCATE TABLE IF EXISTS `{database}`.`exposures_first`"),
        ] {
            ch.client()
                .query_raw(&sql)
                .execute()
                .await
                .map_err(|e| failure(&ch.map_error(&e)))?;
        }
        Ok(())
    }

    async fn purge_payload_objects(&self) -> Result<(), wrapt_plugins_api::PurgeFailure> {
        use wrapt_files::StoreError;
        if !self.store.is_available() {
            // An unavailable store (removed configuration, failed startup) proves nothing about
            // what was published: the purge refuses until the store answers again.
            tracing::warn!("the A/B payload purge found no object store");
            return Err(wrapt_plugins_api::PurgeFailure(
                "the object store is not available; restore it, then purge".to_owned(),
            ));
        }
        let failure = |e: &StoreError| {
            tracing::warn!(error = %e, "the A/B payload purge failed");
            wrapt_plugins_api::PurgeFailure("the object store did not answer".to_owned())
        };
        let keys = match self.store.list_keys(&self.bucket, "").await {
            Ok(keys) => keys,
            // A bucket that was never created holds nothing (the store itself answered).
            Err(StoreError::NotFound) => return Ok(()),
            Err(e) => return Err(failure(&e)),
        };
        for key in keys {
            self.store
                .delete_all_versions(&self.bucket, &key)
                .await
                .map_err(|e| failure(&e))?;
        }
        Ok(())
    }
}

/// `wrapt_ab_clickhouse::SCHEMA` as the runner's [`SchemaSpec`] (plain data on both sides).
static MIGRATIONS: LazyLock<Vec<Migration>> = LazyLock::new(|| {
    SCHEMA
        .migrations
        .iter()
        .map(|m| Migration {
            version: m.version,
            name: m.name,
            sql: m.sql,
        })
        .collect()
});

/// The A/B tests ClickHouse schema as a runner spec.
pub(crate) fn schema_spec() -> SchemaSpec {
    SchemaSpec {
        owner: SCHEMA.owner,
        databases: SCHEMA.databases,
        ledger_database: SCHEMA.ledger_database,
        migrations: MIGRATIONS.as_slice(),
    }
}

/// Registers the A/B tests ClickHouse schema. It runs after analytics' (registration order is
/// migration order): the view is chained on `analytics.experiment_exposures`.
pub(crate) fn register_clickhouse(app: &mut AppBuilder) {
    app.set_origin(wrapt_ab_api::MODULE);
    app.clickhouse_schema(schema_spec());
}

/// `ExposureReader` over `experiments.exposures_first` (plan D14): the module reads only its own
/// table, never `analytics.*`.
///
/// The table keeps one aggregated row per unit (first exposure time and variation, the distinct
/// variations), so the cutoff applies to a unit's **first** exposure, a unit that has more than
/// one variation is a crossover whatever the cutoff, and the last exposure is the latest first
/// exposure.
#[derive(Debug, Clone)]
pub struct ClickHouseExposureReader {
    clickhouse: ClickHouse,
}

impl ClickHouseExposureReader {
    /// A reader over this handle; the database name comes from the handle's placeholder map.
    #[must_use]
    pub fn new(clickhouse: ClickHouse) -> Self {
        Self { clickhouse }
    }

    fn database(&self) -> String {
        self.clickhouse
            .databases()
            .get("experiments")
            .unwrap_or("experiments")
            .to_owned()
    }
}

/// One group of the reader's query.
#[derive(Debug, clickhouse::Row, serde::Deserialize)]
struct ExposureGroup {
    arm: String,
    day: i64,
    crossover: u8,
    units: u64,
    first_ms: i64,
    last_ms: i64,
}

fn timestamp_of(ms: i64) -> Option<Timestamp> {
    jiff::Timestamp::from_millisecond(ms)
        .ok()
        .map(Timestamp::from_jiff)
}

#[async_trait]
impl ExposureReader for ClickHouseExposureReader {
    async fn read(
        &self,
        experiment_key: &str,
        phase: i64,
        unit_type: ExperimentUnit,
        as_of: Timestamp,
    ) -> Result<ExposureCounts, AbError> {
        let database = self.database();
        let spec = wrapt_ab::exposed_units(&database, experiment_key, phase, unit_type, as_of);
        // The same units as the snapshot's `exposed` CTE, but crossovers kept and flagged.
        let sql = format!(
            "SELECT arm, day, crossover, count() AS units, min(ts_ms) AS first_ms, max(ts_ms) AS last_ms FROM \
             (SELECT argMinMerge(first_variation) AS arm, \
                     length(groupUniqArrayMerge(variations)) > 1 AS crossover, \
                     toInt64(toUnixTimestamp64Milli(min(first_ts))) AS ts_ms, \
                     intDiv(ts_ms, 86400000) AS day \
              FROM {database}.exposures_first \
              WHERE experiment_key = {{abx_key:String}} AND phase = {{abx_phase:UInt16}} \
                AND unit_type = {{abx_unit:String}} \
              GROUP BY namespace, unit_id \
              HAVING min(first_ts) <= {{abx_as_of:DateTime64(3, 'UTC')}}) \
             GROUP BY arm, day, crossover"
        );
        let compiled = Compiled {
            sql,
            params: spec.params.into_iter().map(sql_param).collect(),
        };
        let groups: Vec<ExposureGroup> = exec_rows(&self.clickhouse, &compiled, &[])
            .await
            .map_err(|e| {
                tracing::warn!(error = %e, "the exposure counts could not be read");
                AbError::Unavailable
            })?;
        let mut counts = ExposureCounts::default();
        let (mut first, mut last) = (None::<i64>, None::<i64>);
        for g in groups {
            first = Some(first.map_or(g.first_ms, |f| f.min(g.first_ms)));
            last = Some(last.map_or(g.last_ms, |l| l.max(g.last_ms)));
            if g.crossover == 1 {
                counts.crossover_units += g.units;
            } else {
                *counts.units_per_arm.entry(g.arm.clone()).or_default() += g.units;
                counts.daily.push(DailyUnits {
                    day: g.day,
                    variant_key: g.arm,
                    units: g.units,
                });
            }
        }
        counts
            .daily
            .sort_by(|a, b| (a.day, &a.variant_key).cmp(&(b.day, &b.variant_key)));
        counts.first_exposure_at = first.and_then(timestamp_of);
        counts.last_exposure_at = last.and_then(timestamp_of);
        Ok(counts)
    }
}

fn sql_param(p: QueryParam) -> SqlParam {
    SqlParam {
        name: p.name,
        value: match p.value {
            QueryValue::String(v) => SqlValue::String(v),
            QueryValue::Int64(v) => SqlValue::Int64(v),
            QueryValue::UInt64(v) => SqlValue::UInt64(v),
            QueryValue::UInt16(v) => SqlValue::UInt16(v),
            QueryValue::Float64(v) => SqlValue::Float64(v),
            QueryValue::DateTime64(v) => SqlValue::DateTime64(v),
            QueryValue::Float64Array(v) => SqlValue::Float64Array(v),
            QueryValue::StringArray(v) => SqlValue::StringArray(v),
            QueryValue::UInt16Array(v) => SqlValue::UInt16Array(v),
            QueryValue::UuidArray(v) => SqlValue::UuidArray(v),
        },
    }
}

fn query_param(p: SqlParam) -> QueryParam {
    QueryParam {
        name: p.name,
        value: match p.value {
            SqlValue::String(v) => QueryValue::String(v),
            SqlValue::Int64(v) => QueryValue::Int64(v),
            SqlValue::UInt64(v) => QueryValue::UInt64(v),
            SqlValue::UInt16(v) => QueryValue::UInt16(v),
            SqlValue::Float64(v) => QueryValue::Float64(v),
            SqlValue::DateTime64(v) => QueryValue::DateTime64(v),
            SqlValue::Float64Array(v) => QueryValue::Float64Array(v),
            SqlValue::StringArray(v) => QueryValue::StringArray(v),
            SqlValue::UInt16Array(v) => QueryValue::UInt16Array(v),
            SqlValue::UuidArray(v) => QueryValue::UuidArray(v),
        },
    }
}

/// C3 as the A/B tests module's `MetricSource` (plan D13): the catalog for `metric`, and
/// `compile_unit_values` for `unit_values`. The caller's context is passed through, so the
/// catalog's own access rules (source scopes) apply to who attaches or reads a metric.
pub(crate) struct CatalogMetrics {
    service: wrapt_analytics::Service,
    /// The platform ClickHouse handle the snapshot query runs on; `None` when ClickHouse is
    /// not configured.
    clickhouse: Option<ClickHouse>,
}

/// One row of the snapshot query (ADR-0072 section 11): the sums of one arm, with the cap.
#[derive(Debug, clickhouse::Row, serde::Deserialize)]
struct SumsRow {
    arm: String,
    n: u64,
    cap: f64,
    sum: f64,
    sum_sq: f64,
    sum_den: f64,
    sum_den_sq: f64,
    sum_num_den: f64,
    sum_x: f64,
    sum_x_sq: f64,
    sum_xy: f64,
    sum_z: f64,
    sum_z_sq: f64,
    sum_xz: f64,
    sum_yz: f64,
    sum_dx: f64,
    sum_dz: f64,
}

/// The snapshot query over a per-unit values query: caps `y` and forms every sum the engine
/// needs (the shape of `wrapt_analytics::compile::unit_values::compile_evaluate`, plus the
/// cap value). The cap is the percentile of the pooled **positive** values, or a fixed value.
fn snapshot_query(values: &UnitValuesSql, cap: Option<Capping>) -> Result<Compiled, AbError> {
    let mut params: Vec<SqlParam> = values.params.iter().cloned().map(sql_param).collect();
    // `cc` is the cap in effect (NaN: none); `y` is capped by it identically in every arm.
    let (cte, join, cc) = match cap {
        None => (String::new(), String::new(), "nan".to_owned()),
        Some(Capping::Value(v)) => {
            if !v.is_finite() {
                return Err(AbError::Unavailable);
            }
            params.push(SqlParam {
                name: "abx_cap".to_owned(),
                value: SqlValue::Float64(v),
            });
            (
                String::new(),
                String::new(),
                "toFloat64({abx_cap:Float64})".to_owned(),
            )
        }
        Some(Capping::Percentile(p)) => {
            if !(p > 0.0 && p <= 100.0) {
                return Err(AbError::Unavailable);
            }
            (
                format!(
                    ", cap AS (SELECT quantileExactIf({:?})(value, value > 0) AS c FROM uv)",
                    p / 100.0
                ),
                " CROSS JOIN cap".to_owned(),
                "if(isFinite(c) AND c > 0, c, nan)".to_owned(),
            )
        }
    };
    let sql = format!(
        "WITH uv AS ({inner}){cte} \
         SELECT arm, toUInt64(count()) AS n, any(cc) AS cap, sum(yc) AS sum, \
         sum(yc * yc) AS sum_sq, sum(d) AS sum_den, sum(d * d) AS sum_den_sq, \
         sum(yc * d) AS sum_num_den, sum(x) AS sum_x, sum(x * x) AS sum_x_sq, \
         sum(x * yc) AS sum_xy, sum(z) AS sum_z, sum(z * z) AS sum_z_sq, sum(x * z) AS sum_xz, \
         sum(yc * z) AS sum_yz, sum(d * x) AS sum_dx, sum(d * z) AS sum_dz FROM (\
         SELECT arm, if(isNaN(cc), value, least(value, cc)) AS yc, cc, denominator AS d, \
         pre_value AS x, pre_denominator AS z FROM (\
         SELECT arm, value, denominator, pre_value, pre_denominator, {cc} AS cc FROM uv{join})) \
         GROUP BY arm ORDER BY arm",
        inner = values.sql,
    );
    Ok(Compiled { sql, params })
}

/// The sums of one arm as the engine's `ArmStats`.
fn arm_sums_of(r: SumsRow, ratio: bool, cuped: bool) -> ArmSums {
    ArmSums {
        arm: r.arm,
        stats: ArmStats {
            n: r.n,
            sum: r.sum,
            sum_sq: r.sum_sq,
            ratio: ratio.then_some(RatioStats {
                den_sum: r.sum_den,
                den_sum_sq: r.sum_den_sq,
                num_den_sum: r.sum_num_den,
            }),
            cov: cuped.then(|| CovStats {
                sum: r.sum_x,
                sum_sq: r.sum_x_sq,
                sum_xy: r.sum_xy,
                ratio: ratio.then_some(RatioCovStats {
                    pre_den_sum: r.sum_z,
                    pre_den_sum_sq: r.sum_z_sq,
                    pre_num_pre_den_sum: r.sum_xz,
                    num_pre_den_sum: r.sum_yz,
                    den_pre_num_sum: r.sum_dx,
                    den_pre_den_sum: r.sum_dz,
                }),
            }),
        },
        cap: r.cap.is_finite().then_some(r.cap),
    }
}

/// A catalog failure as the A/B tests module reports it: an unknown or unreadable metric is
/// `NotFound`/`Forbidden`, a rejected request keeps the catalog's field errors, and everything
/// that means "the catalog or the store cannot answer now" (module off, store unconfigured or
/// down, timeout, load shedding, revenue facts not built) is `MetricsUnavailable`.
fn map_analytics(error: AnalyticsError) -> AbError {
    match error {
        AnalyticsError::NotFound => AbError::NotFound,
        AnalyticsError::Forbidden => AbError::Forbidden,
        AnalyticsError::Invalid(fields) => AbError::Invalid(fields),
        AnalyticsError::UnsupportedMetricType(kind) => AbError::Invalid(vec![FieldError::new(
            "/metrics",
            "unsupported_metric_type",
            format!("The metric type {kind} cannot be used in an experiment yet."),
        )]),
        AnalyticsError::QueryTooLarge => AbError::Invalid(vec![FieldError::new(
            "/metrics",
            "query_too_large",
            "The metric is too large to compute for this experiment.",
        )]),
        AnalyticsError::Disabled
        | AnalyticsError::Unavailable
        | AnalyticsError::RevenueUnavailable
        | AnalyticsError::QueryTimeout
        | AnalyticsError::Busy { .. } => AbError::MetricsUnavailable,
        other => {
            tracing::error!(reason = other.reason(), "the metric catalog failed");
            AbError::Unavailable
        }
    }
}

fn catalog_version(version: i64) -> Result<u32, AbError> {
    u32::try_from(version)
        .ok()
        .filter(|v| *v >= 1)
        .ok_or(AbError::NotFound)
}

fn unit_type(unit: ExperimentUnit) -> UnitType {
    match unit {
        ExperimentUnit::Visitor => UnitType::Visitor,
        ExperimentUnit::User => UnitType::User,
        ExperimentUnit::Account => UnitType::Account,
    }
}

fn spec_duration(text: &str, at: &str) -> Result<wrapt_analytics_api::SpecDuration, AbError> {
    text.parse().map_err(|_| {
        AbError::Invalid(vec![FieldError::new(
            at,
            "invalid_duration",
            "Use a duration such as 7d, 48h or 2w.",
        )])
    })
}

#[async_trait]
impl MetricSource for CatalogMetrics {
    fn experiments_database(&self) -> String {
        self.clickhouse
            .as_ref()
            .and_then(|ch| ch.databases().get("experiments").map(str::to_owned))
            .unwrap_or_else(|| "experiments".to_owned())
    }

    /// The baseline of a conversion or retention metric over the last `days` days, from C3's
    /// daily series (`query_metric`): the rate is the converted units over the anchored units
    /// of the complete days, the variance is `p(1 - p)`, and the eligible units per day are the
    /// anchored units of all days over `days`. C3 stores no unit that has not consented where
    /// consent is required, so those units are not counted (O5 option a). Other metric types
    /// have no per-unit variance in C3 yet, so they are a field error (DT4b follow-up).
    async fn baseline(
        &self,
        cx: &Ctx,
        metric: &MetricInfo,
        audience: Option<&str>,
        days: u32,
    ) -> Result<Baseline, AbError> {
        let _ = audience;
        let version = catalog_version(metric.version)?;
        let found = CatalogService::version(&self.service, cx, &metric.key, version)
            .await
            .map_err(map_analytics)?;
        if !matches!(
            found.spec.metric_type,
            MetricType::Conversion | MetricType::Retention
        ) {
            return Err(AbError::Invalid(vec![FieldError::new(
                "/metric",
                "baseline_unavailable",
                "The catalog gives a baseline for conversion and retention metrics only. Enter the baseline and variance by hand.",
            )]));
        }
        let response = QueryService::query_metric(
            &self.service,
            cx,
            &metric.key,
            MetricQueryRequest {
                version: Some(version),
                range: TimeRange::Last {
                    last: spec_duration(&format!("{days}d"), "/days")?,
                },
                grain: Some(Grain::Day),
                segments: Vec::new(),
                filters: Vec::new(),
                compare: None,
                timezone: Some("UTC".to_owned()),
                explain: false,
            },
        )
        .await
        .map_err(map_analytics)?;
        let points: Vec<_> = response
            .series
            .iter()
            .find(|s| s.segment.is_empty())
            .map(|s| s.points.as_slice())
            .unwrap_or_default()
            .to_vec();
        let (mut converted, mut anchored, mut all_units) = (0.0_f64, 0.0_f64, 0.0_f64);
        for p in &points {
            let den = p.denominator.unwrap_or(0.0);
            all_units += den;
            // Days whose window has not closed yet would understate the rate.
            if p.complete {
                converted += p.numerator.unwrap_or(0.0);
                anchored += den;
            }
        }
        if anchored <= 0.0 {
            return Err(AbError::Invalid(vec![FieldError::new(
                "/metric",
                "no_baseline_data",
                "The metric has no completed data in the last 28 days. Enter the baseline by hand.",
            )]));
        }
        let rate = converted / anchored;
        #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
        let units = anchored.round() as u64;
        Ok(Baseline {
            mean: rate,
            variance: rate * (1.0 - rate),
            units,
            eligible_units_per_day: all_units / f64::from(days.max(1)),
            audience_applied: false,
        })
    }

    async fn arm_sums(
        &self,
        _cx: &Ctx,
        values: &UnitValuesSql,
        cap: Option<Capping>,
        ratio: bool,
        cuped: bool,
    ) -> Result<Vec<ArmSums>, AbError> {
        let Some(clickhouse) = &self.clickhouse else {
            return Err(AbError::MetricsUnavailable);
        };
        let compiled = snapshot_query(values, cap)?;
        let rows: Vec<SumsRow> = exec_rows(clickhouse, &compiled, &[]).await.map_err(|e| {
            tracing::warn!(error = %e, "the snapshot sums could not be read");
            AbError::Unavailable
        })?;
        Ok(rows
            .into_iter()
            .map(|r| arm_sums_of(r, ratio, cuped))
            .collect())
    }

    async fn metric(&self, cx: &Ctx, key: &str, version: i64) -> Result<MetricInfo, AbError> {
        let version = catalog_version(version)?;
        let found = CatalogService::version(&self.service, cx, key, version)
            .await
            .map_err(|e| match e {
                // A malformed key is an unknown metric to the caller.
                AnalyticsError::Invalid(_) => AbError::NotFound,
                other => map_analytics(other),
            })?;
        let spec = found.spec;
        Ok(MetricInfo {
            key: found.key,
            version: i64::from(found.version),
            name: spec.name,
            unit: spec.unit.as_str().to_owned(),
            metric_type: spec.metric_type.as_str().to_owned(),
            direction: match spec.direction {
                wrapt_analytics_api::Direction::Increase => MetricDirection::Increase,
                wrapt_analytics_api::Direction::Decrease => MetricDirection::Decrease,
            },
        })
    }

    async fn unit_values(
        &self,
        cx: &Ctx,
        metric: &MetricInfo,
        unit: ExperimentUnit,
        exposures: ExposureSpec,
        window: Option<UnitWindow>,
        pre_window: Option<String>,
    ) -> Result<UnitValuesSql, AbError> {
        let version = catalog_version(metric.version)?;
        let phase = u16::try_from(exposures.phase).map_err(|_| AbError::NotFound)?;
        // The metric's own experiment window unless the caller overrides it.
        let window = match window {
            Some(w) => ExposureWindow {
                window: Window {
                    from: WindowFrom::Exposure,
                    offset: w
                        .offset
                        .as_deref()
                        .map(|o| spec_duration(o, "/window/offset"))
                        .transpose()?,
                    length: spec_duration(&w.length, "/window/length")?,
                },
                require_full_window: w.require_full_window,
            },
            None => {
                let found = CatalogService::version(&self.service, cx, &metric.key, version)
                    .await
                    .map_err(map_analytics)?;
                let own = found.spec.experiment.ok_or_else(|| {
                    AbError::Invalid(vec![FieldError::new(
                        "/metrics",
                        "no_experiment_window",
                        "The metric has no experiment window; give it one in the catalog.",
                    )])
                })?;
                ExposureWindow {
                    window: own.window,
                    require_full_window: own.require_full_window,
                }
            }
        };
        let pre_window = pre_window
            .as_deref()
            .map(|p| spec_duration(p, "/pre_window"))
            .transpose()?;
        let source = ExposureSource {
            experiment_key: exposures.experiment_key,
            phase,
            unit_type: unit_type(exposures.unit_type),
            sql: exposures.sql,
            params: exposures.params.into_iter().map(sql_param).collect(),
        };
        let compiled = QueryService::compile_unit_values(
            &self.service,
            cx,
            MetricRef {
                key: metric.key.clone(),
                version,
            },
            unit_type(unit),
            source,
            window,
            pre_window,
        )
        .await
        .map_err(map_analytics)?;
        Ok(UnitValuesSql {
            sql: compiled.sql,
            params: compiled.params.into_iter().map(query_param).collect(),
            data_through: compiled.data_through,
            columns: compiled.columns,
        })
    }
}

/// The metric source of this process: the catalog and `compile_unit_values` of the analytics
/// module (plan D13). The A/B tests service uses it; tests and the results job reach C3 through
/// the same adapter.
#[must_use]
pub fn metric_source(p: &Platform) -> Arc<dyn MetricSource> {
    Arc::new(CatalogMetrics {
        service: super::analytics::gated(p),
        clickhouse: p.clickhouse.clone(),
    })
}

/// A ClickHouse string literal.
fn literal(text: &str) -> String {
    format!("'{}'", text.replace('\\', "\\\\").replace('\'', "\\'"))
}

/// Unit ids per statement, so one subject cannot build an oversized query.
const SUBJECT_CHUNK: usize = 500;

/// Rows of `find` returned at most, so one subject cannot exhaust memory.
const SUBJECT_ROWS_MAX: usize = 100_000;

/// `ExposureSubjects` over `experiments.exposures_first` (plan D26): the C15 handler's reads and
/// its lightweight `DELETE`. The module itself holds no ClickHouse client.
#[derive(Debug, Clone)]
pub struct ClickHouseExposureSubjects {
    clickhouse: ClickHouse,
}

impl ClickHouseExposureSubjects {
    /// A store over this handle; the database name comes from the handle's placeholder map.
    #[must_use]
    pub fn new(clickhouse: ClickHouse) -> Self {
        Self { clickhouse }
    }

    fn database(&self) -> String {
        self.clickhouse
            .databases()
            .get("experiments")
            .unwrap_or("experiments")
            .to_owned()
    }

    /// The `WHERE` clauses for the selectors, one per chunk of unit ids.
    fn conditions(units: &[UnitSelector]) -> Vec<String> {
        let mut out = Vec::new();
        for unit in units {
            let ids: Vec<&String> = unit.unit_ids.iter().collect();
            for chunk in ids.chunks(SUBJECT_CHUNK) {
                let list = chunk
                    .iter()
                    .map(|id| literal(id))
                    .collect::<Vec<_>>()
                    .join(",");
                let namespace = unit
                    .namespace
                    .as_deref()
                    .map(|n| format!(" AND namespace = {}", literal(n)))
                    .unwrap_or_default();
                out.push(format!(
                    "unit_type = {}{namespace} AND unit_id IN ({list})",
                    literal(&unit.unit_type)
                ));
            }
        }
        out
    }

    fn failed(&self, error: &clickhouse::error::Error) -> AbError {
        tracing::warn!(error = %self.clickhouse.map_error(error), "the exposure subjects could not be read");
        AbError::Unavailable
    }
}

#[derive(serde::Deserialize)]
struct SubjectRow {
    experiment_key: String,
    phase: u16,
    unit_type: String,
    namespace: String,
    unit_id: String,
    first_ms: String,
    variant: String,
}

#[async_trait]
impl ExposureSubjects for ClickHouseExposureSubjects {
    async fn namespaces(&self) -> Result<std::collections::BTreeSet<String>, AbError> {
        let sql = format!(
            "SELECT DISTINCT namespace FROM {}.exposures_first ORDER BY namespace LIMIT 10000",
            self.database()
        );
        let found: Vec<String> = self
            .clickhouse
            .client()
            .query_raw(&sql)
            .fetch_all::<String>()
            .await
            .map_err(|e| self.failed(&e))?;
        Ok(found.into_iter().collect())
    }

    async fn find(&self, units: &[UnitSelector]) -> Result<Vec<ExposureRow>, AbError> {
        let database = self.database();
        let mut rows = Vec::new();
        for condition in Self::conditions(units) {
            let sql = format!(
                "SELECT formatRowNoNewline('JSONEachRow', *) FROM (\
                   SELECT experiment_key, phase, unit_type, namespace, unit_id, \
                          toString(toUnixTimestamp64Milli(min(first_ts))) AS first_ms, \
                          argMinMerge(first_variation) AS variant \
                     FROM {database}.exposures_first WHERE {condition} \
                    GROUP BY experiment_key, phase, unit_type, namespace, unit_id \
                    ORDER BY experiment_key, phase, unit_type, namespace, unit_id \
                    LIMIT {SUBJECT_ROWS_MAX})"
            );
            let lines: Vec<String> = self
                .clickhouse
                .client()
                .query_raw(&sql)
                .fetch_all::<String>()
                .await
                .map_err(|e| self.failed(&e))?;
            for line in lines {
                let r: SubjectRow = serde_json::from_str(&line).map_err(|e| {
                    tracing::warn!(error = %e, "an exposure subject row could not be read");
                    AbError::Unavailable
                })?;
                let first = r
                    .first_ms
                    .parse::<i64>()
                    .ok()
                    .and_then(timestamp_of)
                    .ok_or(AbError::Unavailable)?;
                rows.push(ExposureRow {
                    experiment_key: r.experiment_key,
                    phase: r.phase,
                    unit_type: r.unit_type,
                    namespace: r.namespace,
                    unit_id: r.unit_id,
                    first_exposure_at: first,
                    variant: r.variant,
                });
            }
        }
        rows.dedup();
        Ok(rows)
    }

    async fn erase(&self, units: &[UnitSelector]) -> Result<u64, AbError> {
        let database = self.database();
        let mut total = 0;
        for condition in Self::conditions(units) {
            let count = format!(
                "SELECT count() FROM (SELECT 1 FROM {database}.exposures_first WHERE {condition} \
                 GROUP BY experiment_key, phase, unit_type, namespace, unit_id)"
            );
            let n: u64 = self
                .clickhouse
                .client()
                .query_raw(&count)
                .fetch_one::<u64>()
                .await
                .map_err(|e| self.failed(&e))?;
            if n == 0 {
                continue;
            }
            // A lightweight delete: the rows are masked at once and removed by the merges.
            self.clickhouse
                .execute(&format!(
                    "DELETE FROM {database}.exposures_first WHERE {condition}"
                ))
                .await
                .map_err(|e| {
                    tracing::warn!(error = %e, "the exposure subjects could not be deleted");
                    AbError::Unavailable
                })?;
            total += n;
        }
        Ok(total)
    }
}

/// `SubjectExpander` over DT3b's `IdentityService::expand_subject`. The identity graph is
/// per namespace, so user ids are tried in every namespace that has exposures.
struct AnalyticsExpander {
    service: wrapt_analytics::Service,
}

#[async_trait]
impl SubjectExpander for AnalyticsExpander {
    async fn expand(&self, cx: &Ctx, subject: &SubjectKeys) -> Result<ExpandedKeys, AbError> {
        let fail = |e: AnalyticsError| {
            tracing::warn!(error = %e, "the identity walk failed");
            AbError::Unavailable
        };
        let identifiers = wrapt_analytics_api::SubjectIdentifiers {
            emails: subject.emails.clone(),
            user_ids: subject
                .namespaces
                .iter()
                .map(|ns| (ns.clone(), subject.user_ids.clone()))
                .filter(|(_, ids)| !ids.is_empty())
                .collect(),
            anonymous_ids: std::collections::BTreeMap::new(),
            crm_person_refs: subject.person_refs.clone(),
        };
        let expanded =
            wrapt_analytics_api::IdentityService::expand_subject(&self.service, cx, &identifiers)
                .await
                .map_err(fail)?;
        Ok(ExpandedKeys {
            user_ids: expanded.user_ids,
            anonymous_ids: expanded.anonymous_ids,
        })
    }
}

/// The exposure store of the privacy handler: `exposures_first` in ClickHouse, or the empty
/// store when ClickHouse is not configured (no exposure can exist).
#[must_use]
pub fn exposure_subjects(p: &Platform) -> Arc<dyn ExposureSubjects> {
    p.clickhouse
        .clone()
        .map_or_else(<dyn ExposureSubjects>::unavailable, |ch| {
            Arc::new(ClickHouseExposureSubjects::new(ch))
        })
}

/// The expander of the privacy handler, over the analytics identity graph.
#[must_use]
pub fn subject_expander(p: &Platform) -> Arc<dyn SubjectExpander> {
    Arc::new(AnalyticsExpander {
        service: wrapt_analytics::service(super::analytics::deps(p)),
    })
}

/// The A/B tests C15 handler of this process.
#[must_use]
pub fn privacy_handler(p: &Platform) -> AbPrivacy {
    AbPrivacy::new(p.db.clone(), exposure_subjects(p), subject_expander(p))
}

pub fn deps(p: &Platform) -> AbDeps {
    AbDeps {
        db: p.db.clone(),
        graph: p.graph.clone(),
        events: p.events.clone(),
        settings: p.settings.clone(),
        clock: p.clock.clone(),
        jobs: p.late_jobs.clone(),
        identity: p.identity.clone(),
        payloads: payload_store(p),
        // Optional (ADR-0115, PL7): `None` while Tasks is not enabled; a new test is then
        // refused with `tasks_unavailable`.
        tasks: wrapt_plugins_api::Optional::bound(
            wrapt_tasks_api::MODULE,
            Arc::new(p.plugin_gate.clone()),
            wrapt_tasks::service(super::tasks::deps(p)),
        ),
        // The metric catalog (C3). While analytics is turned off or its store is not configured,
        // catalog metrics answer `503 metrics_unavailable` and manual results work.
        metrics: metric_source(p),
        // Exposure counts come from ClickHouse's `exposures_first`; without ClickHouse, health
        // runs the date-based checks only.
        exposures: p
            .clickhouse
            .clone()
            .map_or_else(<dyn ExposureReader>::unavailable, |ch| {
                Arc::new(ClickHouseExposureReader::new(ch))
            }),
        properties: Arc::new(AnalyticsProperties {
            service: super::analytics::gated(p),
            clock: p.clock.clone(),
        }),
        // ADR-0112 (PJ7): creates resolve their project.
        projects: Some(Arc::new(p.projects.clone())),
    }
}

/// Registers the purge handler and the enable step (PL7, ADR-0115): the platform's plugin purges
/// call the handler for `ab-tests`; enabling clears the fence set before the enable began and,
/// with ClickHouse configured, restores the first-exposure view a failed purge may have dropped.
fn register_purge(p: &Platform) {
    let search = Arc::new(wrapt_search::Search::new(wrapt_search::SearchDeps {
        db: p.db.clone(),
        graph: p.graph.clone(),
        projects: None,
    }));
    let external = Arc::new(AbExternal {
        clickhouse: p.clickhouse.clone(),
        store: p.files.store.clone(),
        bucket: crate::relocation::storage::bucket_name(
            &p.files.config.bucket_prefix,
            crate::relocation::storage::suffix::FLAGS,
        ),
    });
    p.plugin_purges
        .register(Arc::new(wrapt_ab::AbPluginPurge::new(
            deps(p),
            search,
            external,
        )));
    let for_enable = deps(p);
    let clickhouse = p.clickhouse.clone();
    p.plugin_gate.on_enable(
        "ab-tests",
        Arc::new(move |started| {
            let deps = for_enable.clone();
            let clickhouse = clickhouse.clone();
            Box::pin(async move {
                let cx = Ctx::system("ab.enable", deps.clock.clone());
                // One transaction holds the fence row: a stale callback (a purge set the fence
                // after this enable began) does nothing; otherwise the exposure view is restored
                // first and only then is the fence cleared. A failed restoration leaves the fence
                // set, so A/B writes stay refused until a later enable succeeds.
                wrapt_ab::enable_after_purge(&deps, &cx, started, || async {
                    if let Some(ch) = clickhouse.as_ref() {
                        restore_exposure_view(ch).await?;
                    }
                    Ok(())
                })
                .await
                .map(|_| ())
            })
        }),
    );
}

/// Registers the module: stores the handles it makes in `late` and reads the ones it needs.
pub(crate) fn register(app: &mut AppBuilder, late: &super::lates::Lates) {
    late.ab.set(build(app));
}

/// What the A/B tests add to the shell: the proposal kind `ab.change` (agent extend, re-plan,
/// stop, decision and flag changes; always held for review), the Inbox types (the review request
/// reaches the reviewers and resolves when decided), and the proposal gate (the other
/// dependencies are filled by the module's own job factory).
pub(crate) fn shell(parts: &mut super::shell_parts::ShellParts, late: &super::lates::Lates) {
    let ab = late.ab.get();
    parts.proposals(wrapt_ab::apply_handlers(&ab));
    parts.inbox(
        wrapt_ab_api::MODULE,
        wrapt_ab::inbox_types(),
        wrapt_ab::inbox_describers(),
    );
    parts.conditions(wrapt_ab::condition_checks(ab.clone()));
    parts.bind(move |_, shell| {
        ab.gate().set(shell.proposals());
    });
}

/// Feeds the A/B tests registration items to the composition root: the schema, the graph
/// prefixes `AB` and `FF`, the events, the settings, the registry source, the search provider,
/// the routes, the lifecycle jobs, the stale-flag check and the consumers `ab.tasks` and `ab.meetings`. The returned
/// handle is filled by the first job factory in every process role; the shell adapter's Inbox
/// condition check reads it. The toolsets `ab` and `ab-write` are registered here; the `ab.change` handler and the proposal gate come from the shell adapter. The seeder arrives with a later group.
fn build(app: &mut AppBuilder) -> wrapt_ab::LateAb {
    let late = wrapt_ab::LateAb::new();
    app.module(wrapt_ab_api::MODULE, wrapt_ab::SCHEMA)
        .migrations(wrapt_ab::migrator_spec())
        .graph(wrapt_ab::module_graph())
        .events(wrapt_ab::module_events());
    for spec in wrapt_ab::settings() {
        app.setting(spec);
    }
    for tool in wrapt_ab::mcp_tools(late.clone()) {
        app.mcp_tool(tool);
    }
    app.registry_source_with(|db| wrapt_ab::registry_source(db.clone()));
    app.search_provider_with(|db| wrapt_ab::search_provider(db.clone()));
    app.consumer(wrapt_ab::tasks_consumer(late.clone()));
    app.consumer(wrapt_ab::meetings_consumer(late.clone()));
    app.consumer(wrapt_ab::metrics_consumer(late.clone()));
    let l = late.clone();
    app.job_kind_with(move |p| {
        l.set(deps(p));
        register_purge(p);
        wrapt_ab::start_scheduled_job(deps(p))
    });
    app.job_kind_with(|p| wrapt_ab::archive_due_job(deps(p)));
    app.schedule(wrapt_ab::archive_due_schedule());
    app.job_kind_with(|p| wrapt_ab::retention_logs::retention_job((*p.retention).clone()));
    app.schedule(wrapt_ab::retention_logs::retention_schedule());
    // The stale-flag check (D7): flags at 100% or untouched for 30 days raise `ab.flag_stale`.
    app.job_kind_with(|p| wrapt_ab::flag_stale_job(deps(p)));
    app.schedule(wrapt_ab::flag_stale_schedule());
    // The health and results refresh (D15): a six-hourly sweep over the running experiments, and
    // the final run that stopping enqueues.
    app.job_kind_with(|p| wrapt_ab::refresh_job(deps(p)));
    app.schedule(wrapt_ab::refresh_schedule());
    // The payload publication (D11): the object store write after each recompile.
    app.job_kind_with(|p| wrapt_ab::publish_payload_job(deps(p)));
    // The follow-up tasks of a recorded decision: created after the decision commits.
    app.job_kind_with(|p| wrapt_ab::decision_follow_ups_job(deps(p)));
    // ADR-0112 (PJ7): the first-project backfill of experiments, flags and layers, and the
    // module's report to the rollout gate (registered before the platform exists; the job
    // factory binds it).
    let late_project = wrapt_ab::LateAbAdoption::new();
    // A/B is a removable plugin (PL7): it reports complete while it is not enabled.
    let gate: Arc<OnceLock<PluginGate>> = Arc::new(OnceLock::new());
    app.project_adoption(gated_adoption(
        wrapt_ab::adoption(late_project.clone()),
        gate.clone(),
    ));
    app.job_kind_with(move |p| {
        let _ = gate.set(p.plugin_gate.clone());
        late_project.bind(deps(p));
        wrapt_ab::project_backfill_job(deps(p))
    });
    app.schedule(wrapt_ab::project_backfill_schedule());
    app.routes_with(|p| wrapt_ab::routes(deps(p)));
    // C15 (ADR-0019, plan D26): find, export and erase of the subject's exposures; the registry
    // entry lists every table of the schema and the ClickHouse exposure table.
    // The retention horizons of the two history rules (snapshots of finished experiments, old
    // payload versions) come from the platform's settings; 0 keeps.
    app.privacy_with(|p| {
        wrapt_ab::privacy_entry(
            Arc::new(privacy_handler(p)),
            p.retention.experiments_result_snapshot_days,
            p.retention.experiments_payload_days,
        )
    });
    // The unauthenticated `/flags/v1/*` routes the SDKs fetch (D11): a server extension
    // merges them into the public router outside `/api/v1`, under the standard layers.
    app.server_extension_with("ab.flags", |p| ServerExtension {
        router: wrapt_ab::public_routes(deps(p)),
        tasks: Vec::new(),
    });
    late
}
