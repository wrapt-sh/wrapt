//! The read side of analytics that other crates may call (plan DT3 D15, plan DT4 D13, D14): the
//! watermark, metric series, ad hoc queries, experiment evaluation and `compile_unit_values`.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use wrapt_core::{Ctx, Timestamp};

use crate::AnalyticsError;
use crate::experiment::{
    CompiledUnitValues, EvaluateRequest, EvaluateResult, ExposureSource, ExposureWindow, MetricRef,
    UnitType,
};
use crate::metric::SpecDuration;
use crate::qmodel::{AdHocQuery, AdHocResult, MetricQueryRequest, MetricQueryResponse};

/// How far a property's data is complete (ADR-0060): every event received before this time is in
/// ClickHouse, or is not yet known to be missing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DataThrough {
    /// The property's slug.
    pub property: String,
    /// Reports and exports that need complete data stop here.
    pub data_through: Timestamp,
}

/// The analytics read service.
#[wrapt_core::contract]
#[async_trait]
pub trait QueryService: Send + Sync {
    /// The property's watermark: the minimum of `now - 2 min`, the last error-free reconcile run
    /// less 2 minutes, every unclosed pod's pending and stale manifest state, and the earliest
    /// unloaded missing part of the property.
    ///
    /// # Errors
    /// Disabled, forbidden, not found or a store failure.
    async fn data_through(&self, cx: &Ctx, property: &str) -> Result<DataThrough, AnalyticsError>;

    /// A metric's series (`POST /analytics/metrics/{key}:query`).
    ///
    /// # Errors
    /// Disabled, forbidden, not found, invalid input, a timeout, `busy` or a store failure.
    async fn query_metric(
        &self,
        cx: &Ctx,
        key: &str,
        request: MetricQueryRequest,
    ) -> Result<MetricQueryResponse, AnalyticsError>;

    /// An ad hoc query (`POST /analytics:query`).
    ///
    /// # Errors
    /// As [`QueryService::query_metric`].
    async fn query(&self, cx: &Ctx, query: AdHocQuery) -> Result<AdHocResult, AnalyticsError>;

    /// Per-arm sufficient statistics of pinned metrics for an experiment
    /// (`POST /analytics/experiments/{key}:evaluate`).
    ///
    /// # Errors
    /// As [`QueryService::query_metric`].
    async fn evaluate(
        &self,
        cx: &Ctx,
        experiment_key: &str,
        request: EvaluateRequest,
    ) -> Result<EvaluateResult, AnalyticsError>;

    /// The SQL that returns one row per exposed unit, zeros included, for the stats engine
    /// (ADR-0065, ADR-0072). It computes `data_through` itself.
    ///
    /// # Errors
    /// As [`QueryService::query_metric`].
    async fn compile_unit_values(
        &self,
        cx: &Ctx,
        metric: MetricRef,
        unit_type: UnitType,
        exposures: ExposureSource,
        window: ExposureWindow,
        pre_window: Option<SpecDuration>,
    ) -> Result<CompiledUnitValues, AnalyticsError>;
}
