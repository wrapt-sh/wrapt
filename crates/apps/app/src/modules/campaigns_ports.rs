//! The production adapters of the Campaigns ports (CM3a, ADR-0105 "As built (CM3a)"): goal
//! evaluation, the touch read, the funnel inputs, erasure, metric shape, impact and the launch
//! annotation, each over the `-api` crates of Analytics and the CRM. A read that cannot be had
//! is `PortError` or an `unmeasured_reason`; no adapter invents a number.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_analytics_api::{
    AdHocQuery, AdHocResult, AnalyticsError, AnnotationKind, AnnotationOrigin, AnnotationScope,
    AnnotationService, AttributionDimension, AttributionModel, AttributionQuery,
    CampaignTouchReader, CatalogService, GoalConversion, ImpactQuery, ImpactResponse,
    ImpactService, ImpactStatus, ListAnnotations, MetricQueryRequest, MetricRef, QueryService,
    SessionsQuery, TimeRange,
};
use wrapt_campaigns::ports::{
    Annotations, DealFacts, ExperimentInfo, Experiments, FunnelSource, GoalEvaluator, GoalInput,
    GoalValue, ImpactFigures, ImpactRead, MetricCatalog, MetricInfo, MetricShape, PersonErasure,
    PortError, ResultsFacts, RevenueState, SessionCounts, TouchReader, TouchedPerson,
};
use wrapt_campaigns_api::{GoalModel, Money};
use wrapt_core::principal::DataClass;
use wrapt_core::{Clock, Ctx, Timestamp};
use wrapt_crm_api::{CompanyRevenue, CrmService, DealStatus, PersonStatus};

const DAY_MICROS: f64 = 86_400_000_000.0;

fn days_between(from: Timestamp, to: Timestamp) -> f64 {
    let micros = i128::from(to.as_microsecond()) - i128::from(from.as_microsecond());
    #[allow(clippy::cast_precision_loss)]
    let d = micros as f64 / DAY_MICROS;
    d
}

fn range(from: Timestamp, to: Timestamp) -> TimeRange {
    TimeRange::Between { from, to }
}

/// Why a read failed, as the `unmeasured_reason` the measurement shows.
fn reason_of(e: &AnalyticsError) -> &'static str {
    match e {
        AnalyticsError::UnsupportedMetricShape(_) => "unsupported_metric_shape",
        AnalyticsError::Disabled => "analytics_disabled",
        AnalyticsError::Forbidden => "forbidden",
        AnalyticsError::NotFound => "metric_not_found",
        _ => "unavailable",
    }
}

/// One attribution read.
struct Attribute {
    metric: MetricRef,
    campaign: Option<String>,
    model: AttributionModel,
    dimension: AttributionDimension,
    from: Timestamp,
    to: Timestamp,
    lookback_days: u32,
}

/// Goal evaluation over the C3 query layer.
pub(super) struct Evaluator {
    pub(super) query: Arc<dyn QueryService>,
    pub(super) catalog: Arc<dyn CatalogService>,
}

impl Evaluator {
    async fn version_of(
        &self,
        cx: &Ctx,
        key: &str,
        pinned: Option<i32>,
    ) -> Result<u32, AnalyticsError> {
        match pinned {
            Some(v) => u32::try_from(v).map_err(|_| AnalyticsError::Internal),
            None => Ok(self.catalog.get(cx, key).await?.current_version),
        }
    }

    async fn attribution(
        &self,
        cx: &Ctx,
        a: Attribute,
    ) -> Result<(Vec<wrapt_analytics_api::AttributionRow>, u64, Timestamp), AnalyticsError> {
        let result = self
            .query
            .query(
                cx,
                AdHocQuery::Attribution(AttributionQuery {
                    properties: Vec::new(),
                    conversion: None,
                    metric: Some(a.metric),
                    filters: Vec::new(),
                    campaign: a.campaign,
                    model: a.model,
                    dimension: a.dimension,
                    range: range(a.from, a.to),
                    lookback_days: Some(a.lookback_days),
                    explain: false,
                    namespace: None,
                }),
            )
            .await?;
        match result {
            AdHocResult::Attribution { rows, total, meta } => Ok((rows, total, meta.freshness)),
            _ => Err(AnalyticsError::Internal),
        }
    }
}

#[async_trait]
impl GoalEvaluator for Evaluator {
    async fn evaluate(&self, cx: &Ctx, goal: &GoalInput) -> Result<GoalValue, PortError> {
        let unmeasured = |reason: &str| GoalValue {
            unmeasured_reason: Some(reason.to_owned()),
            ..GoalValue::default()
        };
        let version = match self
            .version_of(cx, &goal.metric_key, goal.metric_version)
            .await
        {
            Ok(v) => v,
            Err(e) => return Ok(unmeasured(reason_of(&e))),
        };
        let metric = MetricRef {
            key: goal.metric_key.clone(),
            version,
        };
        if goal.model == GoalModel::Observational {
            // The whole population over the range: converting persons, counted once each. The
            // attribution total is that count for a person-level metric (summing day buckets of
            // a `unique` series would count a returning person once per day).
            return Ok(
                match self
                    .attribution(
                        cx,
                        Attribute {
                            metric,
                            campaign: None,
                            model: AttributionModel::LastNonDirect,
                            dimension: AttributionDimension::Channel,
                            from: goal.from,
                            to: goal.to,
                            lookback_days: goal.lookback_days,
                        },
                    )
                    .await
                {
                    Ok((_, total, through)) => GoalValue {
                        value: Some(count(total)),
                        data_through: Some(through),
                        ..GoalValue::default()
                    },
                    Err(e) => unmeasured(reason_of(&e)),
                },
            );
        }
        let model = match goal.model {
            GoalModel::First => AttributionModel::First,
            GoalModel::Influenced => AttributionModel::Influenced,
            _ => AttributionModel::LastNonDirect,
        };
        let credited = self
            .attribution(
                cx,
                Attribute {
                    metric,
                    campaign: Some(goal.slug.clone()),
                    model,
                    dimension: AttributionDimension::Campaign,
                    from: goal.from,
                    to: goal.to,
                    lookback_days: goal.lookback_days,
                },
            )
            .await;
        Ok(match credited {
            Ok((rows, _, through)) => {
                let slug = goal.slug.to_lowercase();
                let value = rows
                    .iter()
                    .find(|r| r.value.to_lowercase() == slug)
                    .map_or(0, |r| r.conversions);
                GoalValue {
                    value: Some(count(value)),
                    data_through: Some(through),
                    // The event-level figures behind the coverage cannot be read with the
                    // existing kinds (no consent field on events), so the coverage says unknown.
                    conversions: None,
                    unmeasured_reason: None,
                }
            }
            Err(e) => unmeasured(reason_of(&e)),
        })
    }

    async fn metric_rate(
        &self,
        cx: &Ctx,
        metric_key: &str,
        metric_version: i32,
        from: Timestamp,
        to: Timestamp,
    ) -> Result<Option<f64>, PortError> {
        let days = days_between(from, to);
        if days <= 0.0 {
            return Ok(None);
        }
        let version = u32::try_from(metric_version).map_err(|_| PortError)?;
        let response = match self
            .query
            .query_metric(
                cx,
                metric_key,
                MetricQueryRequest {
                    version: Some(version),
                    range: range(from, to),
                    grain: Some(wrapt_analytics_api::Grain::Day),
                    segments: Vec::new(),
                    filters: Vec::new(),
                    compare: None,
                    timezone: None,
                    explain: false,
                },
            )
            .await
        {
            Ok(r) => r,
            Err(AnalyticsError::NotFound | AnalyticsError::Forbidden) => return Ok(None),
            Err(_) => return Err(PortError),
        };
        let Some(total) = response.series.iter().find(|s| s.segment.is_empty()) else {
            return Ok(None);
        };
        let (mut num, mut den, mut sum, mut any) = (0.0, 0.0, 0.0, false);
        let mut ratio = true;
        for p in &total.points {
            if let Some(v) = p.value {
                sum += v;
                any = true;
            }
            match (p.numerator, p.denominator) {
                (Some(n), Some(d)) => {
                    num += n;
                    den += d;
                }
                _ => ratio = false,
            }
        }
        if !any {
            return Ok(None);
        }
        // A ratio is already a rate; any other series is a per-day mean (a day without a point
        // counts as zero).
        Ok(if ratio && den > 0.0 {
            Some(num / den)
        } else if ratio {
            None
        } else {
            Some(sum / days)
        })
    }
}

fn count(n: u64) -> f64 {
    #[allow(clippy::cast_precision_loss)]
    let v = n as f64;
    v
}

fn signed(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// The membership read, as the system principal: whether a person may be shown is the Campaigns
/// service's rule (`dc:crm.pii`), not Analytics'.
pub(super) struct Touches {
    pub(super) reader: Arc<dyn CampaignTouchReader>,
    pub(super) clock: Arc<dyn Clock>,
}

#[async_trait]
impl TouchReader for Touches {
    async fn persons_touched(
        &self,
        _cx: &Ctx,
        goal: &GoalInput,
    ) -> Result<Vec<TouchedPerson>, PortError> {
        let system = Ctx::system("campaigns", self.clock.clone());
        let version = goal.metric_version.ok_or(PortError)?;
        let people = self
            .reader
            .persons_touched(
                &system,
                GoalConversion {
                    metric_key: goal.metric_key.clone(),
                    metric_version: u32::try_from(version).map_err(|_| PortError)?,
                    filters: Vec::new(),
                },
                &goal.slug,
                range(goal.from, goal.to),
                goal.lookback_days,
            )
            .await
            .map_err(|_| PortError)?;
        Ok(people
            .into_iter()
            .map(|p| TouchedPerson {
                person_key: p.crm_person_key,
                converted_at: p.converted_at,
                first_touch_at: p.first_touch_at,
                last_touch_at: p.last_touch_at,
                touch_count: p.touch_count,
                sourced: p.sourced,
                influenced: p.influenced,
                last_non_direct: p.last_non_direct,
            })
            .collect())
    }
}

/// Funnel inputs: sessions through the query layer, deals and revenue through the CRM.
pub(super) struct Funnel {
    pub(super) query: Arc<dyn QueryService>,
    pub(super) crm: Arc<dyn CrmService>,
}

#[async_trait]
impl FunnelSource for Funnel {
    async fn sessions(
        &self,
        cx: &Ctx,
        slug: &str,
        from: Timestamp,
        to: Timestamp,
    ) -> Result<SessionCounts, PortError> {
        let result = self
            .query
            .query(
                cx,
                AdHocQuery::Sessions(SessionsQuery {
                    range: range(from, to),
                    dimension: "utm_campaign".to_owned(),
                    limit: Some(1000),
                    filters: Vec::new(),
                    include_internal: false,
                    include_bots: false,
                    explain: false,
                    namespace: None,
                }),
            )
            .await
            .map_err(|_| PortError)?;
        let AdHocResult::Sessions { rows, meta } = result else {
            return Err(PortError);
        };
        let slug = slug.to_lowercase();
        let (mut total, mut engaged) = (0_i64, 0.0_f64);
        let mut engaged_known = true;
        for row in rows.iter().filter(|r| r.value.to_lowercase() == slug) {
            total += signed(row.sessions);
            match row.engaged_rate {
                Some(rate) => engaged += rate * count(row.sessions),
                None => engaged_known = false,
            }
        }
        #[allow(clippy::cast_possible_truncation)]
        let engaged = (engaged_known && total > 0).then(|| engaged.round() as i64);
        Ok(SessionCounts {
            total,
            // The query layer has no `utm_content` dimension: the per-link split is empty.
            per_code: BTreeMap::new(),
            engaged,
            data_through: Some(meta.freshness),
        })
    }

    async fn deals(
        &self,
        cx: &Ctx,
        company_keys: &[String],
        since: Timestamp,
    ) -> Result<DealFacts, PortError> {
        let pipelines: BTreeMap<String, String> = self
            .crm
            .pipeline_currencies(cx)
            .await
            .map_err(|_| PortError)?
            .into_iter()
            .map(|p| (p.slug, p.currency))
            .collect();
        let (mut qualified, mut won) = (0_i64, 0_i64);
        let mut pipeline: BTreeMap<String, i64> = BTreeMap::new();
        let mut won_value: BTreeMap<String, i64> = BTreeMap::new();
        let (mut hidden, mut shown) = (false, false);
        let mut mrr: BTreeMap<String, i64> = BTreeMap::new();
        for key in company_keys {
            let company = match self.crm.company(cx, key).await {
                Ok(c) => c,
                Err(wrapt_crm_api::CrmError::NotFound) => continue,
                Err(_) => return Err(PortError),
            };
            for summary in &company.deals {
                let deal = self
                    .crm
                    .deal(cx, &summary.key)
                    .await
                    .map_err(|_| PortError)?;
                if deal.created_at < since {
                    continue;
                }
                qualified += 1;
                let currency = pipelines.get(&deal.pipeline).cloned().unwrap_or_default();
                let value = deal.value_cents.unwrap_or(0).max(0);
                match deal.status {
                    DealStatus::Open if !currency.is_empty() => {
                        *pipeline.entry(currency).or_default() += value;
                    }
                    DealStatus::Won => {
                        won += 1;
                        if !currency.is_empty() {
                            *won_value.entry(currency).or_default() += value;
                        }
                    }
                    _ => {}
                }
            }
            match self.crm.company_revenue(cx, key).await {
                Ok(CompanyRevenue::Hidden) => hidden = true,
                Ok(CompanyRevenue::Shown { totals, .. }) => {
                    shown = true;
                    for t in totals {
                        *mrr.entry(t.currency).or_default() += t.mrr_cents.max(0);
                    }
                }
                Ok(CompanyRevenue::None) | Err(wrapt_crm_api::CrmError::NotFound) => {}
                Err(_) => return Err(PortError),
            }
        }
        let money = |m: BTreeMap<String, i64>| -> Vec<Money> {
            m.into_iter()
                .map(|(currency, amount_minor)| Money {
                    amount_minor,
                    currency,
                })
                .collect()
        };
        let revenue = if hidden {
            RevenueState::Hidden
        } else if shown {
            RevenueState::Known {
                won_value: money(won_value),
                mrr: money(mrr),
            }
        } else {
            RevenueState::Absent
        };
        Ok(DealFacts {
            qualified,
            pipeline: money(pipeline),
            won,
            revenue,
        })
    }
}

/// A person is erased when the CRM says so.
pub(super) struct Erasure(pub(super) Arc<dyn CrmService>);

#[async_trait]
impl PersonErasure for Erasure {
    async fn is_erased(&self, cx: &Ctx, person_key: &str) -> Result<bool, PortError> {
        match self.0.person(cx, person_key).await {
            Ok(p) => Ok(p.status == PersonStatus::Erased),
            Err(wrapt_crm_api::CrmError::NotFound) => Ok(false),
            Err(_) => Err(PortError),
        }
    }
}

/// A goal metric is a `unique` metric with a person unit (the attribution path counts persons).
pub(super) struct Shape(pub(super) Arc<dyn CatalogService>);

#[async_trait]
impl MetricShape for Shape {
    async fn measurable(
        &self,
        cx: &Ctx,
        metric_key: &str,
        metric_version: Option<i32>,
    ) -> Result<Result<(), String>, PortError> {
        let version = match metric_version {
            Some(v) => u32::try_from(v).map_err(|_| PortError)?,
            None => match self.0.get(cx, metric_key).await {
                Ok(m) => m.current_version,
                Err(AnalyticsError::NotFound) => return Ok(Err("the metric was not found".into())),
                Err(_) => return Err(PortError),
            },
        };
        match self.0.version(cx, metric_key, version).await {
            Ok(v) => Ok(wrapt_analytics::compile::attribution::check_metric_shape(
                &v.spec,
            )),
            Err(AnalyticsError::NotFound) => Ok(Err("the metric version was not found".into())),
            Err(_) => Err(PortError),
        }
    }
}

/// The impact readout of the launch annotation.
pub(super) struct Impact(pub(super) Arc<dyn ImpactService>);

#[async_trait]
impl ImpactRead for Impact {
    async fn impact(
        &self,
        cx: &Ctx,
        annotation_id: Uuid,
        metric_key: &str,
    ) -> Result<Option<ImpactFigures>, PortError> {
        let response: ImpactResponse = match self
            .0
            .query(
                cx,
                ImpactQuery::ByAnnotation {
                    annotation_id,
                    metric_keys: Some(vec![metric_key.to_owned()]),
                },
            )
            .await
        {
            Ok(r) => r,
            Err(AnalyticsError::NotFound | AnalyticsError::Forbidden) => return Ok(None),
            Err(_) => return Err(PortError),
        };
        let Some(r) = response
            .items
            .into_iter()
            .find(|r| r.metric_key == metric_key)
        else {
            return Ok(None);
        };
        let status = match r.status {
            ImpactStatus::Final | ImpactStatus::Provisional => "ok",
            ImpactStatus::Pending => "pending",
            ImpactStatus::InsufficientData => "insufficient_data",
            ImpactStatus::Confounded => "confounded",
        };
        Ok(Some(ImpactFigures {
            metric_version: i32::try_from(r.metric_version).ok(),
            estimate: r.estimate,
            ci_low: r.ci_low,
            ci_high: r.ci_high,
            status: status.to_owned(),
            flags: r.flags,
        }))
    }
}

/// The launch annotation, written as the system principal (only it may insert an automatic one).
pub(super) struct LaunchAnnotations {
    pub(super) service: Arc<dyn AnnotationService>,
    pub(super) clock: Arc<dyn Clock>,
}

#[async_trait]
impl Annotations for LaunchAnnotations {
    async fn launched(&self, _: &Ctx, _: &str, _: &str, _: Timestamp) -> Result<(), PortError> {
        // The durable `campaigns.annotate_launch` job writes it.
        Ok(())
    }

    async fn launch_annotation(
        &self,
        _cx: &Ctx,
        key: &str,
        name: &str,
        at: Timestamp,
        ends_at: Option<Timestamp>,
        source_entity_id: Uuid,
    ) -> Result<Uuid, PortError> {
        let system = Ctx::system("campaigns", self.clock.clone());
        let label: String = name.chars().take(200).collect();
        let annotation = wrapt_analytics_api::AutoAnnotation {
            dedupe_key: format!("campaign-launch:{key}"),
            kind: AnnotationKind::Campaign,
            origin: AnnotationOrigin::Campaign,
            namespace: None,
            at,
            ends_at: ends_at.filter(|e| *e > at),
            scope: AnnotationScope::default(),
            reference: Some(key.to_owned()),
            label: if label.is_empty() {
                key.to_owned()
            } else {
                label
            },
            source_entity_id: Some(source_entity_id),
        };
        if let Some(made) = self
            .service
            .insert_if_absent(&system, annotation)
            .await
            .map_err(|_| PortError)?
        {
            return Ok(made.id);
        }
        // It was there already (a retry after a crash): read the id back.
        let mut cursor = None;
        for _ in 0..20 {
            let page = self
                .service
                .list(
                    &system,
                    ListAnnotations {
                        kind: Some(AnnotationKind::Campaign),
                        reference: Some(key.to_owned()),
                        cursor: cursor.clone(),
                        limit: Some(200),
                        ..ListAnnotations::default()
                    },
                )
                .await
                .map_err(|_| PortError)?;
            if let Some(found) = page
                .items
                .iter()
                .find(|a| a.source_entity_id == Some(source_entity_id))
            {
                return Ok(found.id);
            }
            match page.next_cursor {
                Some(c) => cursor = Some(c),
                None => break,
            }
        }
        Err(PortError)
    }

    async fn retitle(&self, _cx: &Ctx, source_entity_id: Uuid) -> Result<(), PortError> {
        let system = Ctx::system("campaigns", self.clock.clone());
        self.service
            .retitle_for_source(&system, source_entity_id)
            .await
            .map(|_| ())
            .map_err(|_| PortError)
    }
}

/// The CRM as the key directory: follows merges and shows names only with `dc:crm.pii`.
pub(super) struct Keys(pub(super) Arc<dyn CrmService>);

impl Keys {
    pub(super) async fn canonical(&self, cx: &Ctx, key: &str) -> Result<Option<String>, PortError> {
        match self.0.person(cx, key).await {
            Ok(p) if p.status == PersonStatus::Active => Ok(Some(p.key)),
            Ok(_) | Err(wrapt_crm_api::CrmError::NotFound) => Ok(None),
            Err(_) => Err(PortError),
        }
    }

    /// The person's current company key; a key is not personal data, so no `dc:crm.pii` check.
    pub(super) async fn company_of(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<Option<String>, PortError> {
        match self.0.person(cx, key).await {
            Ok(p) if p.status != PersonStatus::Erased => Ok(p
                .companies
                .into_iter()
                .find(|a| a.is_current)
                .map(|a| a.company.key)),
            Ok(_) | Err(wrapt_crm_api::CrmError::NotFound | wrapt_crm_api::CrmError::Disabled) => {
                Ok(None)
            }
            Err(_) => Err(PortError),
        }
    }

    pub(super) async fn brief(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<Option<wrapt_campaigns::ports::PersonBrief>, PortError> {
        if !cx.principal().data_classes.contains(DataClass::CrmPii) {
            return Ok(None);
        }
        match self.0.person(cx, key).await {
            Ok(p) if p.status != PersonStatus::Erased => {
                Ok(Some(wrapt_campaigns::ports::PersonBrief {
                    name: p.full_name.unwrap_or_else(|| p.key.clone()),
                    company: p
                        .companies
                        .into_iter()
                        .find(|a| a.is_current)
                        .map(|a| (a.company.key, a.company.name)),
                }))
            }
            Ok(_) | Err(wrapt_crm_api::CrmError::NotFound | wrapt_crm_api::CrmError::Disabled) => {
                Ok(None)
            }
            Err(_) => Err(PortError),
        }
    }
}

/// The deprecated `POST /campaigns/currency:change` forwards to the registry's currency change
/// (ADR-0112, PJ6 B3), so the currency guards apply.
pub struct ProjectCurrency(pub wrapt_projects::Projects);

#[async_trait]
impl wrapt_campaigns::ports::ProjectCurrencyChange for ProjectCurrency {
    async fn change(
        &self,
        cx: &Ctx,
        project: Uuid,
        currency: &str,
    ) -> Result<(), wrapt_projects_api::ProjectsError> {
        use wrapt_projects_api::ProjectsService;
        self.0
            .change_currency(
                cx,
                wrapt_projects_api::ProjectId::from_uuid(project),
                wrapt_projects_api::ChangeCurrency {
                    currency: currency.to_owned(),
                    acknowledge_relabel: false,
                },
            )
            .await
            .map(|_| ())
    }
}

// ---- optional neighbours (PL7 Campaigns T2) ---------------------------------------------------------

/// A port of an optional neighbour plugin: the real adapter while the plugin is enabled, the null
/// object (typed "unavailable") while it is not. The probe is asked on every call.
pub(super) struct Gated<T: ?Sized> {
    pub(super) probe: Arc<dyn wrapt_plugins_api::ModuleProbe>,
    pub(super) module: &'static str,
    pub(super) real: Arc<T>,
    pub(super) null: Arc<T>,
}

impl<T: ?Sized> Gated<T> {
    fn pick(&self) -> &Arc<T> {
        if self.probe.enabled(self.module) {
            &self.real
        } else {
            &self.null
        }
    }

    fn on(&self) -> bool {
        self.probe.enabled(self.module)
    }
}

/// The metric catalog while Analytics is off: every lookup is unavailable.
pub(super) struct NoMetrics;

#[async_trait]
impl MetricCatalog for NoMetrics {
    async fn metric(&self, _: &Ctx, _: &str) -> Result<Option<MetricInfo>, PortError> {
        Err(PortError)
    }
}

#[async_trait]
impl MetricCatalog for Gated<dyn MetricCatalog> {
    async fn metric(&self, cx: &Ctx, key: &str) -> Result<Option<MetricInfo>, PortError> {
        self.pick().metric(cx, key).await
    }
}

#[async_trait]
impl Annotations for Gated<dyn Annotations> {
    fn available(&self) -> bool {
        self.on()
    }

    async fn launched(&self, cx: &Ctx, k: &str, n: &str, at: Timestamp) -> Result<(), PortError> {
        self.pick().launched(cx, k, n, at).await
    }

    async fn launch_annotation(
        &self,
        cx: &Ctx,
        key: &str,
        name: &str,
        at: Timestamp,
        ends_at: Option<Timestamp>,
        source_entity_id: Uuid,
    ) -> Result<Uuid, PortError> {
        if !self.on() {
            return Err(PortError);
        }
        self.real
            .launch_annotation(cx, key, name, at, ends_at, source_entity_id)
            .await
    }

    async fn retitle(&self, cx: &Ctx, id: Uuid) -> Result<(), PortError> {
        // While Analytics is off the annotation keeps the title it had; answering success would
        // complete the access job and leave an org-visible graph title that names the campaign
        // (ADR-0069). Unavailable keeps the job, which waits and retries.
        if !self.on() {
            return Err(PortError);
        }
        self.real.retitle(cx, id).await
    }
}

#[async_trait]
impl GoalEvaluator for Gated<dyn GoalEvaluator> {
    async fn evaluate(&self, cx: &Ctx, goal: &GoalInput) -> Result<GoalValue, PortError> {
        self.pick().evaluate(cx, goal).await
    }

    async fn metric_rate(
        &self,
        cx: &Ctx,
        metric_key: &str,
        metric_version: i32,
        from: Timestamp,
        to: Timestamp,
    ) -> Result<Option<f64>, PortError> {
        self.pick()
            .metric_rate(cx, metric_key, metric_version, from, to)
            .await
    }
}

#[async_trait]
impl TouchReader for Gated<dyn TouchReader> {
    async fn persons_touched(
        &self,
        cx: &Ctx,
        goal: &GoalInput,
    ) -> Result<Vec<TouchedPerson>, PortError> {
        self.pick().persons_touched(cx, goal).await
    }
}

/// Sessions come from Analytics; deals come from the CRM and are asked of the inner source.
#[async_trait]
impl FunnelSource for Gated<dyn FunnelSource> {
    async fn sessions(
        &self,
        cx: &Ctx,
        slug: &str,
        from: Timestamp,
        to: Timestamp,
    ) -> Result<SessionCounts, PortError> {
        self.pick().sessions(cx, slug, from, to).await
    }

    async fn deals(
        &self,
        cx: &Ctx,
        company_keys: &[String],
        since: Timestamp,
    ) -> Result<DealFacts, PortError> {
        self.real.deals(cx, company_keys, since).await
    }
}

#[async_trait]
impl MetricShape for Gated<dyn MetricShape> {
    async fn measurable(
        &self,
        cx: &Ctx,
        metric_key: &str,
        metric_version: Option<i32>,
    ) -> Result<Result<(), String>, PortError> {
        self.pick().measurable(cx, metric_key, metric_version).await
    }
}

#[async_trait]
impl ImpactRead for Gated<dyn ImpactRead> {
    async fn impact(
        &self,
        cx: &Ctx,
        annotation_id: Uuid,
        metric_key: &str,
    ) -> Result<Option<ImpactFigures>, PortError> {
        self.pick().impact(cx, annotation_id, metric_key).await
    }
}

#[async_trait]
impl Experiments for Gated<dyn Experiments> {
    async fn get(&self, cx: &Ctx, key: &str) -> Result<Option<ExperimentInfo>, PortError> {
        self.pick().get(cx, key).await
    }

    async fn results(&self, cx: &Ctx, key: &str) -> Result<Option<ResultsFacts>, PortError> {
        self.pick().results(cx, key).await
    }
}
