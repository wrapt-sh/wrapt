//! The readout service (plan DT6 D5 to D7, ADR-0069 §2): turns an annotation and a certified
//! metric into a stored pre/post readout. It fetches the series, the traffic-mix segments and the
//! confounders, hands them to the pure estimator, and stores the result in
//! `analytics.impact_readout`.
//!
//! Two principals are in play. The **system principal** runs the queries and writes the table, so
//! a readout never depends on who asked first. The **caller** is checked before anything is
//! returned: the metric's source read scope and data class (the catalog's own
//! check), the metric's namespace rules, and the visibility of the annotation's source task and
//! of each confounder's source. A metric the caller may not read is left out of list answers and
//! answers `403` when asked for by key; cached readouts pass the same checks.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde_json::json;
use sha2::{Digest, Sha256};
use uuid::Uuid;
use wrapt_analytics_api::{
    AnalyticsError, CatalogService, EventSelector, Filter, FilterOp, Grain, ImpactQuery,
    ImpactReadout, ImpactResponse, ImpactService, ImpactStatus, ListMetrics, METRIC,
    MetricQueryRequest, MetricSource, MetricSpec, MetricType, MetricUnit, MetricView, Outcome,
    QueryService, RESTRICTED_LABEL, RestrictedChange, TimeRange,
};
use wrapt_core::{Ctx, Timestamp};
use wrapt_graph::{LinkDirection, LinksQuery};

use super::estimate::{
    self, Bucket, CohortWindow, ConfounderInput, EstimateInput, Grain as EstGrain, MetricKind,
    MixInput, Span, bucket_len, bucket_start, secs, span, ts,
};
use super::events;
use super::may_read as may_read_module;
use super::readout_store::{self as table, ReadoutRow, StoredResult};
use super::store::{self, AnnotationRow, ListQuery};
use crate::catalog::may_read as may_read_metric;
use crate::project::{PRODUCT, Term, WEB, namespace_project};
use crate::service::{Service, unavailable};
use crate::watermark::{all_properties, watermarks};
use wrapt_analytics_api::AnnotationKind;

/// Readouts computed in one call; the rest are persisted as `pending`.
const MAX_COMPUTED: usize = 20;
/// Metric keys of one by-annotation request.
const MAX_KEYS: usize = 20;
const DAY: i64 = 86_400;
const CONFOUNDER_LIMIT: i64 = 500;
/// The most annotations "what moved" ranks.
const WHAT_MOVED_LIMIT: i64 = 500;

fn invalid(pointer: &str, code: &str, message: &str) -> AnalyticsError {
    AnalyticsError::Invalid(vec![wrapt_core::FieldError::new(pointer, code, message)])
}

/// The computations one call may still start.
pub(super) struct Budget(pub(super) usize);

impl Budget {
    fn take(&mut self) -> bool {
        if self.0 == 0 {
            return false;
        }
        self.0 -= 1;
        true
    }
}

/// A readout that was asked for and not computed yet.
fn pending(annotation_id: Uuid, metric_key: &str, metric_version: u32) -> ImpactReadout {
    ImpactReadout {
        annotation_id,
        metric_key: metric_key.to_owned(),
        metric_version,
        method: estimate::METHOD.to_owned(),
        status: ImpactStatus::Pending,
        estimate: None,
        ci_low: None,
        ci_high: None,
        trend_estimate: None,
        trend_disagrees: false,
        no_clear_change: false,
        n_pre: None,
        n_post: None,
        pre: None,
        post: None,
        confounders: Vec::new(),
        flags: Vec::new(),
        checked_dimensions: Vec::new(),
        data_through: None,
        computed_at: None,
        final_at: None,
    }
}

/// How a metric's windows are built.
struct Shape {
    kind: MetricKind,
    grain: EstGrain,
    cohort: Option<CohortWindow>,
}

fn days(duration: wrapt_analytics_api::SpecDuration) -> u32 {
    u32::try_from(duration.as_minutes().div_ceil(1440)).unwrap_or(u32::MAX)
}

fn shape_of(spec: &MetricSpec) -> Result<Shape, AnalyticsError> {
    let kind = match spec.metric_type {
        MetricType::Ratio | MetricType::Conversion | MetricType::Retention | MetricType::Mean => {
            MetricKind::Pooled
        }
        MetricType::Count | MetricType::Unique | MetricType::Sum => MetricKind::Level,
        other => {
            return Err(AnalyticsError::UnsupportedMetricType(
                other.as_str().to_owned(),
            ));
        }
    };
    let cohort = match (spec.metric_type, spec.window) {
        (MetricType::Conversion | MetricType::Retention, Some(w)) => Some(CohortWindow {
            offset_days: w.offset.map_or(0, days),
            length_days: days(w.length),
        }),
        _ => None,
    };
    Ok(Shape {
        kind,
        grain: if spec.grain == Grain::Week {
            EstGrain::Week
        } else {
            EstGrain::Day
        },
        cohort,
    })
}

fn names_of(selector: &EventSelector) -> Vec<String> {
    selector.names().into_iter().map(str::to_owned).collect()
}

/// Every event name a definition reads.
fn events_of(spec: &MetricSpec) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut add = |selector: &EventSelector| out.extend(names_of(selector));
    if let Some(e) = &spec.event {
        add(e);
    }
    for measure in [&spec.numerator, &spec.denominator].into_iter().flatten() {
        add(&measure.event);
    }
    if let Some(p) = &spec.population {
        add(&p.anchor.event);
    }
    if let Some(Outcome::Event(e)) = &spec.outcome {
        add(&e.event);
    }
    out
}

fn ceil_bucket(t: i64, grain: EstGrain) -> i64 {
    let start = bucket_start(t, grain);
    if start == t {
        t
    } else {
        start + bucket_len(grain)
    }
}

/// The filters of an annotation's scope: a `property in` filter, and a `path in` filter of exact
/// paths for web metrics (globs are noted, not applied). What cannot be applied is returned as a note.
fn scope_filters(
    properties: &[String],
    paths: &[String],
    source: MetricSource,
) -> (Vec<Filter>, Vec<String>) {
    let mut filters = Vec::new();
    let mut notes = Vec::new();
    if !properties.is_empty() {
        filters.push(Filter {
            field: "property".to_owned(),
            op: FilterOp::In,
            value: Some(json!(properties)),
        });
    }
    if !paths.is_empty() {
        let wild = |p: &str| p.contains('*') || p.contains('?');
        if source != MetricSource::Web {
            notes.push("skipped:path (the metric's source has no paths)".to_owned());
        } else if paths.iter().all(|p| !wild(p)) {
            filters.push(Filter {
                field: "path".to_owned(),
                op: FilterOp::In,
                value: Some(json!(paths)),
            });
        } else if let [glob] = paths
            && let Some(prefix) = glob.strip_suffix('*')
            && !prefix.is_empty()
            && !wild(prefix)
        {
            // One `prefix*` glob is C3's `starts_with` (DT4b).
            filters.push(Filter {
                field: "path".to_owned(),
                op: FilterOp::StartsWith,
                value: Some(json!(prefix)),
            });
        } else {
            // Filters are AND-ed: several globs, or globs beside exact paths, are no one filter.
            notes.push(
                "skipped:path (only exact paths or one `prefix*` glob can be applied)".to_owned(),
            );
        }
    }
    (filters, notes)
}

/// The traffic-mix dimensions to check for a metric, as `(name, field)`, and the notes for those
/// that are skipped.
fn mix_dimensions(spec: &MetricSpec) -> (Vec<(&'static str, &'static str)>, Vec<String>) {
    let mut wanted: Vec<(&'static str, &'static str)> = Vec::new();
    let mut notes = Vec::new();
    let mut skip = |name: &str, why: &str| notes.push(format!("skipped:{name} ({why})"));
    if spec.source == MetricSource::Revenue {
        for name in ["channel", "country", "account.plan"] {
            skip(name, "revenue facts carry no event dimensions");
        }
        return (wanted, notes);
    }
    if spec.unit == MetricUnit::Account {
        skip("channel", "account metrics are mixed by plan and size");
        skip("country", "account metrics are mixed by plan and size");
        wanted.push(("account.plan", "account.plan"));
        wanted.push(("company.org_size", "company.org_size"));
    } else {
        wanted.push(("channel", "person.first_touch_channel"));
        wanted.push(("country", "country"));
        if spec.source == MetricSource::Web {
            skip("account.plan", "web events carry no account");
        } else {
            wanted.push(("account.plan", "account.plan"));
        }
    }
    let (ok, bad): (Vec<_>, Vec<_>) = wanted
        .into_iter()
        .partition(|(_, field)| crate::fields::FieldResolver::resolve(field).is_ok());
    for (name, _) in bad {
        notes.push(format!("skipped:{name} (not in the dimension catalog)"));
    }
    (ok, notes)
}

/// The bucket of a point.
fn bucket_of(p: &wrapt_analytics_api::Point) -> Bucket {
    Bucket {
        start: p.t,
        numerator: p.numerator.unwrap_or(0.0),
        denominator: p.denominator.unwrap_or(0.0),
        value: p.value.unwrap_or(f64::NAN),
        complete: p.complete,
    }
}

/// Everything read from Postgres to compute (and to decide whether to compute).
struct Prepared {
    shape: Shape,
    span: Span,
    /// The range of the series, epoch seconds: `[from, to)`.
    fetch: (i64, i64),
    filters: Vec<Filter>,
    notes: Vec<String>,
    confounders: Vec<AnnotationRow>,
    has_experiment: bool,
    data_through: Timestamp,
    hash: String,
    /// When the preparation (and so the computation) happened.
    now: Timestamp,
}

fn same_day(a: Timestamp, b: Timestamp) -> bool {
    secs(a).div_euclid(DAY) == secs(b).div_euclid(DAY)
}

fn hash_of(parts: &[String]) -> String {
    let mut h = Sha256::new();
    for part in parts {
        h.update(part.as_bytes());
        h.update([0]);
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn seed_of(hash: &str) -> u64 {
    // The first 8 bytes of the digest are the first 16 hex digits.
    u64::from_str_radix(hash.get(..16).unwrap_or("0"), 16).unwrap_or(0)
}

fn disjoint(a: &[String], b: &[String]) -> bool {
    !a.is_empty() && !b.is_empty() && !a.iter().any(|x| b.contains(x))
}

impl Service {
    pub(super) fn system_cx(&self) -> Ctx {
        Ctx::system("analytics", self.deps.clock.clone())
    }

    /// Serves a stored row for `caller`: confounders whose source task the caller may not see
    /// become placeholders.
    async fn serve(&self, caller: &Ctx, row: &ReadoutRow) -> Result<ImpactReadout, AnalyticsError> {
        let Some(stored) = &row.result else {
            return Ok(pending(
                row.annotation_id,
                &row.metric_key,
                row.metric_version,
            ));
        };
        let mut readout = stored.readout.clone();
        let sources: Vec<Uuid> = stored.confounder_sources.values().copied().collect();
        if sources.is_empty() {
            return Ok(readout);
        }
        let mut tx = self.begin(caller).await?;
        let visible: HashSet<Uuid> = self
            .deps
            .graph
            .filter_visible(&mut tx, caller.principal(), &sources)
            .await
            .map_err(unavailable)?;
        for c in &mut readout.confounders {
            let hidden = stored
                .confounder_sources
                .get(&c.annotation_id)
                .is_some_and(|s| !visible.contains(s));
            if hidden {
                c.label = RESTRICTED_LABEL.to_owned();
                c.reference = None;
                c.restricted = true;
            }
        }
        Ok(readout)
    }

    /// The metric asked for by key, readable by the caller and certified.
    async fn certified_metric(
        &self,
        caller: &Ctx,
        key: &str,
    ) -> Result<MetricView, AnalyticsError> {
        let view = CatalogService::get(self, &self.system_cx(), key).await?;
        if !may_read_metric(caller, view.source) {
            return Err(AnalyticsError::Forbidden);
        }
        // A metric of a project the caller does not reach does not exist for them (ADR-0112
        // decisions 12 and 13): its namespace's owning project decides.
        {
            let mut tx = self.begin(caller).await?;
            self.authorize_namespace(
                caller,
                &mut tx,
                PRODUCT,
                wrapt_authz::Action::Read,
                &view.namespace,
            )
            .await?;
        }
        if view.certified_version.is_none() {
            return Err(AnalyticsError::MetricNotCertified);
        }
        Ok(view)
    }

    /// Whether a metric of `namespace` may be read against an annotation of `project`: the
    /// namespace's owning project is the annotation's (a namespace nobody owns is open). Decides every pairing, cold or cached.
    async fn metric_in_project(
        &self,
        project: Option<Uuid>,
        namespace: &str,
    ) -> Result<bool, AnalyticsError> {
        let mut tx = self.begin(&self.system_cx()).await?;
        let owner = namespace_project(&mut tx, namespace).await?;
        Ok(owner.is_none_or(|o| Some(o) == project))
    }

    /// The metrics a readout is made for when none are named (plan D6), readable by the caller.
    pub(super) async fn default_metrics(
        &self,
        caller: &Ctx,
        ann: &AnnotationRow,
    ) -> Result<Vec<MetricView>, AnalyticsError> {
        let sys = self.system_cx();
        let mut keys: Vec<String> = Vec::new();
        if let Some(task) = ann.source_entity_id {
            let mut tx = self.begin(&sys).await?;
            let page = self
                .deps
                .graph
                .links(
                    &mut tx,
                    sys.principal(),
                    task,
                    &LinksQuery {
                        direction: LinkDirection::Both,
                        prefix: Some(METRIC),
                        limit: 200,
                        ..LinksQuery::default()
                    },
                )
                .await
                .map_err(unavailable)?;
            keys.extend(page.items.iter().map(|i| i.other.canonical_ref.to_string()));
        }
        let catalog = self
            .catalog_page(&sys, ann.namespace.as_deref(), None)
            .await?;
        if keys.is_empty() {
            keys.extend(
                catalog
                    .iter()
                    .filter(|m| m.tags.iter().any(|t| t == "headline"))
                    .map(|m| m.key.clone()),
            );
        }
        let scope_events: BTreeSet<&String> = ann.scope.events.iter().collect();
        let mut out: Vec<MetricView> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let eligible = |view: &MetricView| {
            view.certified_version.is_some()
                && view.status != wrapt_analytics_api::MetricStatus::Deprecated
                && ann.namespace.as_ref().is_none_or(|n| *n == view.namespace)
                && may_read_metric(caller, view.source)
        };
        for key in &keys {
            match CatalogService::get(self, &sys, key).await {
                Ok(view) => {
                    if eligible(&view) && seen.insert(view.key.clone()) {
                        out.push(view);
                    }
                }
                Err(AnalyticsError::NotFound) => {}
                Err(other) => return Err(other),
            }
        }
        if !scope_events.is_empty() {
            for summary in &catalog {
                if summary.certified_version.is_none() || seen.contains(&summary.key) {
                    continue;
                }
                let view = CatalogService::get(self, &sys, &summary.key).await?;
                if eligible(&view)
                    && events_of(&view.spec)
                        .iter()
                        .any(|e| scope_events.contains(e))
                    && seen.insert(view.key.clone())
                {
                    out.push(view);
                }
            }
        }
        let mut allowed = Vec::with_capacity(out.len());
        for view in out {
            if self
                .metric_in_project(ann.project_id, &view.namespace)
                .await?
            {
                allowed.push(view);
            }
        }
        Ok(allowed)
    }

    /// Up to 500 catalog rows of a namespace (every namespace when `None`).
    async fn catalog_page(
        &self,
        sys: &Ctx,
        namespace: Option<&str>,
        tag: Option<&str>,
    ) -> Result<Vec<wrapt_analytics_api::MetricSummary>, AnalyticsError> {
        let mut out = Vec::new();
        let mut cursor = None;
        for _ in 0..5 {
            let page = CatalogService::list(
                self,
                sys,
                ListMetrics {
                    namespace: namespace.map(str::to_owned),
                    tag: tag.map(str::to_owned),
                    cursor: cursor.clone(),
                    limit: Some(100),
                    ..ListMetrics::default()
                },
            )
            .await?;
            out.extend(page.items);
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        Ok(out)
    }

    /// Reads what a computation needs from Postgres. `None` when the annotation does not apply to
    /// the metric (another namespace, or properties outside the metric's namespace).
    async fn prepare(
        &self,
        sys: &Ctx,
        ann: &AnnotationRow,
        view: &MetricView,
        version: u32,
        spec: &MetricSpec,
        now: Timestamp,
    ) -> Result<Option<Prepared>, AnalyticsError> {
        if ann.namespace.as_ref().is_some_and(|n| *n != view.namespace) {
            return Ok(None);
        }
        let shape = shape_of(spec)?;
        let sp = span(ann.at, shape.grain, shape.cohort);
        let mut tx = self.begin(sys).await?;
        let properties = all_properties(&mut tx).await?;
        let own: Vec<_> = properties
            .iter()
            .filter(|p| p.namespace == view.namespace)
            .collect();
        let scope_props: Vec<String> = ann
            .scope
            .properties
            .iter()
            .filter(|s| own.iter().any(|p| &p.slug == *s))
            .cloned()
            .collect();
        if !ann.scope.properties.is_empty() && scope_props.is_empty() {
            return Ok(None);
        }
        let marks = watermarks(&mut tx, &own, now).await?;
        let through = marks
            .iter()
            .map(|(_, t)| *t)
            .min()
            .unwrap_or_else(|| ts(secs(now) - 120));
        let (filters, notes) = scope_filters(&scope_props, &ann.scope.paths, view.source);
        let others = store::list(
            &mut tx,
            &ListQuery {
                namespace: Some(&view.namespace),
                from: Some(ts(sp.pre_start)),
                to: Some(ts(sp.post_end)),
                kind: None,
                reference: None,
                after: None,
                descending: false,
                limit: CONFOUNDER_LIMIT,
                term: &Term::Legacy,
            },
        )
        .await?;
        // Only the annotation's own project's changes confound it (ADR-0112): a change with no
        // namespace of another project matches the namespace filter but is not this project's.
        let project = ann.project_id;
        let confounders: Vec<AnnotationRow> = others
            .into_iter()
            .filter(|o| {
                o.id != ann.id
                    && o.project_id == project
                    && !disjoint(&scope_props, &o.scope.properties)
            })
            .collect();
        let has_experiment = match &ann.reference {
            Some(reference) => store::list(
                &mut tx,
                &ListQuery {
                    namespace: None,
                    from: None,
                    to: None,
                    kind: Some(AnnotationKind::Experiment),
                    reference: Some(reference),
                    after: None,
                    descending: false,
                    limit: 50,
                    term: &Term::Legacy,
                },
            )
            .await?
            .iter()
            .any(|o| o.id != ann.id && o.project_id == project),
            None => false,
        };
        drop(tx);
        let fetch_to = sp.post_end.min(ceil_bucket(secs(through), shape.grain));
        let mut ids: Vec<String> = confounders.iter().map(|c| c.id.to_string()).collect();
        ids.sort();
        let floored = secs(through).div_euclid(DAY) * DAY;
        let hash = hash_of(&[
            "impact-v1".to_owned(),
            view.key.clone(),
            version.to_string(),
            ann.id.to_string(),
            secs(ann.at).to_string(),
            format!(
                "{},{},{},{},{}",
                sp.fetch_from, sp.pre_start, sp.pre_end, sp.post_start, sp.post_end
            ),
            serde_json::to_string(&json!({"properties": scope_props, "paths": ann.scope.paths}))
                .unwrap_or_default(),
            floored.to_string(),
            ids.join(","),
            has_experiment.to_string(),
        ]);
        Ok(Some(Prepared {
            shape,
            span: sp,
            fetch: (sp.fetch_from, fetch_to),
            filters,
            notes,
            confounders,
            has_experiment,
            data_through: through,
            hash,
            now,
        }))
    }

    /// Fetches the series and the mix, runs the estimator and returns the result to store.
    async fn compute(
        &self,
        sys: &Ctx,
        ann: &AnnotationRow,
        view: &MetricView,
        version: u32,
        spec: &MetricSpec,
        p: &Prepared,
    ) -> Result<StoredResult, AnalyticsError> {
        let grain = match p.shape.grain {
            EstGrain::Day => Grain::Day,
            EstGrain::Week => Grain::Week,
        };
        let request = |from: i64, to: i64, segments: Vec<String>| MetricQueryRequest {
            version: Some(version),
            range: TimeRange::Between {
                from: ts(bucket_start(from, p.shape.grain)),
                to: ts(to),
            },
            grain: Some(grain),
            segments,
            filters: p.filters.clone(),
            compare: None,
            timezone: Some("UTC".to_owned()),
            explain: false,
        };
        let (from, to) = p.fetch;
        let mut data_through = p.data_through;
        let mut buckets: Vec<Bucket> = Vec::new();
        if to > from {
            let response =
                QueryService::query_metric(self, sys, &view.key, request(from, to, Vec::new()))
                    .await?;
            data_through = response.meta.freshness;
            if let Some(series) = response.series.first() {
                buckets = series.points.iter().map(bucket_of).collect();
            }
        }

        let sp = p.span;
        let len = bucket_len(p.shape.grain);
        let lag = p.shape.cohort.map_or(0, |c| {
            (i64::from(c.offset_days) + i64::from(c.length_days)) * DAY
        });
        let (dims, mut notes) = mix_dimensions(spec);
        let mut mix: Vec<MixInput> = Vec::new();
        if to > sp.pre_start {
            for (name, field) in dims {
                let response = QueryService::query_metric(
                    self,
                    sys,
                    &view.key,
                    request(sp.pre_start, to, vec![field.to_owned()]),
                )
                .await;
                let response = match response {
                    Ok(r) => r,
                    Err(AnalyticsError::Invalid(_)) => {
                        notes.push(format!("skipped:{name} (the metric cannot be split by it)"));
                        continue;
                    }
                    Err(other) => return Err(other),
                };
                let (mut pre, mut post): (BTreeMap<String, f64>, BTreeMap<String, f64>) =
                    (BTreeMap::new(), BTreeMap::new());
                for series in &response.series {
                    let value = series.segment.get(field).cloned().unwrap_or_default();
                    for point in series.points.iter().filter(|pt| pt.complete) {
                        let start = secs(point.t);
                        #[allow(clippy::cast_precision_loss, reason = "unit counts")]
                        let weight = match p.shape.kind {
                            MetricKind::Pooled => point.denominator.unwrap_or(0.0),
                            MetricKind::Level => point.units.unwrap_or(0) as f64,
                        };
                        if start >= sp.pre_start && start + len <= sp.pre_end {
                            *pre.entry(value.clone()).or_default() += weight;
                        } else if start >= sp.post_start
                            && start + len <= sp.post_end
                            && start + len + lag <= secs(data_through)
                        {
                            *post.entry(value.clone()).or_default() += weight;
                        }
                    }
                }
                let (pre_total, post_total): (f64, f64) = (pre.values().sum(), post.values().sum());
                if pre_total <= 0.0 || post_total <= 0.0 {
                    notes.push(format!("skipped:{name} (no data in a window)"));
                    continue;
                }
                let shares = |m: BTreeMap<String, f64>, total: f64| -> BTreeMap<String, f64> {
                    m.into_iter().map(|(k, v)| (k, v / total)).collect()
                };
                mix.push(MixInput {
                    dimension: name.to_owned(),
                    pre_shares: shares(pre, pre_total),
                    post_shares: shares(post, post_total),
                });
            }
        } else {
            notes.extend(
                dims.into_iter()
                    .map(|(n, _)| format!("skipped:{n} (no data in a window)")),
            );
        }

        let mut sources = BTreeMap::new();
        let confounders: Vec<ConfounderInput> = p
            .confounders
            .iter()
            .map(|c| {
                if let Some(source) = c.source_entity_id {
                    sources.insert(c.id, source);
                }
                ConfounderInput {
                    annotation_id: c.id,
                    kind: c.kind,
                    label: c.label.clone(),
                    reference: c.reference.clone(),
                    restricted: false,
                }
            })
            .collect();
        let input = EstimateInput {
            annotation_id: ann.id,
            metric_key: view.key.clone(),
            metric_version: version,
            change_at: ann.at,
            kind: p.shape.kind,
            grain: p.shape.grain,
            cohort: p.shape.cohort,
            buckets,
            data_through,
            computed_at: p.now,
            confounders,
            mix,
            has_experiment_on_same_ref: p.has_experiment,
            seed: seed_of(&p.hash),
        };
        let mut readout = estimate::estimate(&input);
        readout.checked_dimensions.extend(p.notes.iter().cloned());
        readout.checked_dimensions.extend(notes);
        Ok(StoredResult {
            readout,
            confounder_sources: sources,
        })
    }

    /// One annotation's readout of one metric for `caller`: from the table when it is frozen or
    /// its inputs did not change today, else computed (while the budget lasts) or left pending.
    /// `None` when the annotation does not apply to the metric.
    pub(super) async fn readout_for(
        &self,
        caller: &Ctx,
        ann: &AnnotationRow,
        view: &MetricView,
        budget: &mut Budget,
    ) -> Result<Option<ImpactReadout>, AnalyticsError> {
        let sys = self.system_cx();
        let now = caller.now();
        if ann.namespace.as_ref().is_some_and(|n| *n != view.namespace) {
            return Ok(None);
        }
        // Before any stored row is served: the metric must belong to the annotation's project.
        if !self
            .metric_in_project(ann.project_id, &view.namespace)
            .await?
        {
            return Ok(None);
        }
        let Some(certified) = view.certified_version else {
            return Err(AnalyticsError::MetricNotCertified);
        };
        let existing = {
            let mut tx = self.begin(&sys).await?;
            table::find(&mut tx, ann.id, &view.key).await?
        };
        if let Some(row) = &existing
            && row.frozen()
        {
            return self.serve(caller, row).await.map(Some);
        }
        // The version pinned at the first computation, else the certified one.
        let version = existing.as_ref().map_or(certified, |r| r.metric_version);
        let spec = CatalogService::version(self, &sys, &view.key, version)
            .await?
            .spec;
        let Some(prepared) = self.prepare(&sys, ann, view, version, &spec, now).await? else {
            return Ok(None);
        };
        if let Some(row) = &existing
            && row.status != ImpactStatus::Pending
            && row.inputs_hash.as_deref() == Some(prepared.hash.as_str())
            && row.computed_at.is_some_and(|at| same_day(at, now))
        {
            return self.serve(caller, row).await.map(Some);
        }
        if !budget.take() {
            // Out of budget: a stale computed row is served as it is; otherwise the readout is
            // recorded as asked for.
            if let Some(row) = &existing
                && row.status != ImpactStatus::Pending
            {
                return self.serve(caller, row).await.map(Some);
            }
            let mut tx = self.begin(&sys).await?;
            table::insert_pending(&mut tx, ann.id, &view.key, version, now).await?;
            tx.commit().await.map_err(unavailable)?;
            return Ok(Some(pending(ann.id, &view.key, version)));
        }
        let result = self
            .compute(&sys, ann, view, version, &spec, &prepared)
            .await?;
        let row = ReadoutRow {
            annotation_id: ann.id,
            metric_key: view.key.clone(),
            metric_version: version,
            inputs_hash: Some(prepared.hash.clone()),
            status: result.readout.status,
            requested_at: existing.as_ref().and_then(|r| r.requested_at),
            computed_at: Some(now),
            final_at: result.readout.final_at,
            result: Some(result),
        };
        // The event goes out in the transaction of the write: when a readout is first stored
        // and when it first becomes final. Both are decided from the row locked in that
        // transaction, so concurrent computations emit each transition once and never replace
        // a frozen row.
        let mut tx = self.begin(&sys).await?;
        match table::store_computed(&mut tx, &row).await? {
            table::Stored::Frozen(stored) => {
                tx.commit().await.map_err(unavailable)?;
                return self.serve(caller, &stored).await.map(Some);
            }
            table::Stored::Written {
                first_stored,
                became_final,
            } => {
                if first_stored || became_final {
                    let restricted = !self.org_visible(&mut tx, ann.source_entity_id).await?;
                    let payload = events::impact_payload(
                        ann.id,
                        &row.metric_key,
                        row.metric_version,
                        row.status,
                        row.frozen(),
                        restricted,
                    );
                    events::emit_impact(&self.deps.events, &mut tx, ann, &payload).await?;
                }
            }
        }
        tx.commit().await.map_err(unavailable)?;
        self.serve(caller, &row).await.map(Some)
    }

    /// The annotations behind `rows`, as the caller sees them: whether each is restricted.
    async fn restricted_flags(
        &self,
        caller: &Ctx,
        rows: &[AnnotationRow],
    ) -> Result<Vec<bool>, AnalyticsError> {
        let mut tx = self.begin(caller).await?;
        let visible = self.visible_sources(&mut tx, caller, rows).await?;
        Ok(rows
            .iter()
            .map(|r| r.source_entity_id.is_some_and(|s| !visible.contains(&s)))
            .collect())
    }

    async fn by_annotation(
        &self,
        caller: &Ctx,
        annotation_id: Uuid,
        metric_keys: Option<Vec<String>>,
    ) -> Result<ImpactResponse, AnalyticsError> {
        let ann = {
            let mut tx = self.begin(caller).await?;
            store::fetch(&mut tx, annotation_id, false)
                .await?
                .filter(|a| a.archived_at.is_none())
                .filter(|a| Self::read_term(caller, WEB).allows(a.project_id))
                .ok_or(AnalyticsError::NotFound)?
        };
        let restricted = self
            .restricted_flags(caller, std::slice::from_ref(&ann))
            .await?;
        if restricted.first().copied().unwrap_or(false) {
            return Ok(ImpactResponse {
                items: Vec::new(),
                restricted: vec![restricted_change(&ann)],
            });
        }
        let named = metric_keys.is_some();
        let views = match metric_keys {
            Some(keys) => {
                if keys.len() > MAX_KEYS {
                    return Err(invalid(
                        "/metric_keys",
                        "too_many",
                        "at most 20 metrics per request",
                    ));
                }
                let mut views = Vec::new();
                let mut seen = HashSet::new();
                for key in keys.iter().filter(|k| seen.insert((*k).clone())) {
                    views.push(self.certified_metric(caller, key).await?);
                }
                views
            }
            None => self.default_metrics(caller, &ann).await?,
        };
        let mut budget = Budget(MAX_COMPUTED);
        let mut items = Vec::new();
        for view in &views {
            match self.readout_for(caller, &ann, view, &mut budget).await {
                Ok(Some(readout)) => items.push(readout),
                Ok(None) => {}
                // An automatically selected revenue metric cannot be read before the Revenue
                // build (DT4b): it is left out rather than failing the whole answer.
                Err(AnalyticsError::RevenueUnavailable) if !named => {}
                Err(other) => return Err(other),
            }
        }
        Ok(ImpactResponse {
            items,
            restricted: Vec::new(),
        })
    }

    async fn what_moved(
        &self,
        caller: &Ctx,
        metric_key: &str,
        namespace: Option<&str>,
        from: Timestamp,
        to: Timestamp,
    ) -> Result<ImpactResponse, AnalyticsError> {
        if from >= to {
            return Err(invalid(
                "/from",
                "invalid_range",
                "`from` must be before `to`",
            ));
        }
        let view = self.certified_metric(caller, metric_key).await?;
        if namespace.is_some_and(|n| n != view.namespace) {
            return Ok(ImpactResponse {
                items: Vec::new(),
                restricted: Vec::new(),
            });
        }
        let rows = {
            let mut tx = self.begin(caller).await?;
            store::list(
                &mut tx,
                &ListQuery {
                    namespace: Some(&view.namespace),
                    from: Some(from),
                    to: Some(to),
                    kind: None,
                    reference: None,
                    after: None,
                    descending: false,
                    limit: WHAT_MOVED_LIMIT,
                    term: &Self::read_term(caller, WEB),
                },
            )
            .await?
        };
        let flags = self.restricted_flags(caller, &rows).await?;
        let mut budget = Budget(MAX_COMPUTED);
        let mut items = Vec::new();
        let mut restricted = Vec::new();
        for (ann, hidden) in rows.iter().zip(flags) {
            if hidden {
                restricted.push(restricted_change(ann));
            } else if let Some(readout) = self.readout_for(caller, ann, &view, &mut budget).await? {
                items.push(readout);
            }
        }
        rank(&mut items);
        Ok(ImpactResponse { items, restricted })
    }
}

fn restricted_change(ann: &AnnotationRow) -> RestrictedChange {
    RestrictedChange {
        annotation_id: ann.id,
        kind: ann.kind,
        at: ann.at,
        label: RESTRICTED_LABEL.to_owned(),
        restricted: true,
    }
}

/// The evidence tier of a readout; only pre/post exists now (an experiment is Phase 5, a version
/// split is V1), so every readout is in the same tier.
const fn tier(_readout: &ImpactReadout) -> u8 {
    0
}

/// 0 a clear effect, 1 no clear change, 2 not computed yet, 3 too little data.
fn group(r: &ImpactReadout) -> u8 {
    match r.status {
        ImpactStatus::InsufficientData => 3,
        ImpactStatus::Pending => 2,
        _ if r.estimate.is_none() => 3,
        _ if r.no_clear_change => 1,
        _ => 0,
    }
}

/// |Δ| over the interval width; an interval of no width is as clear as it gets.
fn score(r: &ImpactReadout) -> f64 {
    match (r.estimate, r.ci_low, r.ci_high) {
        (Some(e), Some(lo), Some(hi)) => {
            let width = hi - lo;
            if width > 0.0 {
                e.abs() / width
            } else {
                f64::INFINITY
            }
        }
        _ => 0.0,
    }
}

/// "What moved" order: evidence tier, clear effects before no clear change before the rest, then
/// the larger |Δ| relative to its interval first.
fn rank(items: &mut [ImpactReadout]) {
    items.sort_by(|a, b| {
        tier(a)
            .cmp(&tier(b))
            .then(group(a).cmp(&group(b)))
            .then(score(b).total_cmp(&score(a)))
            .then(a.annotation_id.cmp(&b.annotation_id))
    });
}

#[async_trait::async_trait]
impl ImpactService for Service {
    async fn query(&self, cx: &Ctx, query: ImpactQuery) -> Result<ImpactResponse, AnalyticsError> {
        self.enabled(cx)?;
        if !self
            .deps
            .settings
            .is_on(&crate::settings::ATTRIBUTION_READOUTS, cx.principal())
        {
            return Err(AnalyticsError::ReadoutsDisabled);
        }
        if !may_read_module(cx) {
            return Err(AnalyticsError::Forbidden);
        }
        match query {
            ImpactQuery::ByAnnotation {
                annotation_id,
                metric_keys,
            } => self.by_annotation(cx, annotation_id, metric_keys).await,
            ImpactQuery::WhatMoved {
                metric_key,
                namespace,
                from,
                to,
            } => {
                self.what_moved(cx, &metric_key, namespace.as_deref(), from, to)
                    .await
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn readout(
        id: u128,
        estimate: Option<f64>,
        lo: f64,
        hi: f64,
        status: ImpactStatus,
    ) -> ImpactReadout {
        let mut r = pending(Uuid::from_u128(id), "MET-1", 1);
        r.status = status;
        r.estimate = estimate;
        r.ci_low = estimate.map(|_| lo);
        r.ci_high = estimate.map(|_| hi);
        r.no_clear_change = estimate.is_some() && lo <= 0.0 && 0.0 <= hi;
        r
    }

    #[test]
    fn ranking_puts_clear_effects_first_then_no_clear_change_then_the_rest() {
        let mut items = vec![
            readout(1, None, 0.0, 0.0, ImpactStatus::InsufficientData),
            readout(2, Some(1.0), -2.0, 2.0, ImpactStatus::Provisional),
            readout(3, Some(2.0), 1.0, 3.0, ImpactStatus::Final),
            readout(4, Some(5.0), 4.0, 6.0, ImpactStatus::Confounded),
            readout(5, None, 0.0, 0.0, ImpactStatus::Pending),
            readout(6, Some(9.0), 8.9, 9.1, ImpactStatus::Final),
        ];
        rank(&mut items);
        let order: Vec<u128> = items.iter().map(|r| r.annotation_id.as_u128()).collect();
        // 6: 9 / 0.2 = 45; 4: 5 / 2 = 2.5; 3: 2 / 2 = 1; then no clear change, pending, insufficient.
        assert_eq!(order, [6, 4, 3, 2, 5, 1]);
    }

    #[test]
    fn path_globs_become_filters_or_notes() {
        let (f, n) = scope_filters(&[], &["/a".into(), "/b".into()], MetricSource::Web);
        assert_eq!((f.len(), n.len()), (1, 0));
        // One `prefix*` glob becomes C3's `starts_with` (DT4b), never string comparisons the
        // query validator refuses.
        let (f, n) = scope_filters(&[], &["/pricing/*".into()], MetricSource::Web);
        assert!(n.is_empty(), "{n:?}");
        assert_eq!(f.len(), 1);
        assert_eq!(
            (f[0].field.as_str(), f[0].op, f[0].value.clone()),
            ("path", FilterOp::StartsWith, Some(json!("/pricing/")))
        );
        // Other globs, several prefixes, and globs mixed with exact paths cannot be one filter.
        for paths in [
            vec!["/a/*/b".to_owned()],
            vec!["/a/*".to_owned(), "/b/*".to_owned()],
            vec!["/a/*".to_owned(), "/c".to_owned()],
            vec!["*".to_owned()],
        ] {
            let (f, n) = scope_filters(&[], &paths, MetricSource::Web);
            assert!(f.is_empty() && n.len() == 1, "{paths:?}: {f:?} {n:?}");
            assert!(n[0].starts_with("skipped:path"), "{n:?}");
        }
        let (f, n) = scope_filters(&[], &["/a".into()], MetricSource::Product);
        assert!(f.is_empty() && n.len() == 1);
        let (f, _) = scope_filters(&["alpha".into()], &[], MetricSource::Product);
        assert_eq!(f[0].field, "property");
    }

    #[test]
    fn scope_filters_pass_the_query_validator_of_the_compiler() {
        use crate::compile::filters::{OperandTarget, check_operand};
        use crate::fields::FieldResolver;
        let scopes: [(&[String], usize); 3] = [
            (&["/pricing".into(), "/docs".into()], 0),
            (&["/pricing/*".into()], 0),
            (&["/a/*/b".into(), "/c".into()], 1),
        ];
        for (paths, expected_notes) in scopes {
            let (filters, notes) = scope_filters(&["alpha".into()], paths, MetricSource::Web);
            assert!(!filters.is_empty());
            for (i, f) in filters.iter().enumerate() {
                let field = FieldResolver::resolve(&f.field).expect("a catalog field");
                check_operand(
                    OperandTarget::of(&field),
                    f.op,
                    f.value.as_ref(),
                    &format!("/filters/{i}"),
                )
                .unwrap_or_else(|e| panic!("{paths:?}: {f:?} fails validation: {e:?}"));
            }
            assert_eq!(notes.len(), expected_notes, "{paths:?}: {notes:?}");
        }
    }

    #[test]
    fn a_metric_spec_maps_to_kind_grain_and_cohort_window() {
        let spec = |extra: serde_json::Value| -> MetricSpec {
            let mut base = json!({
                "slug": "m_test", "name": "T", "source": "product", "namespace": "att",
                "type": "count", "unit": "user", "event": "purchase",
            });
            for (k, v) in extra.as_object().unwrap() {
                base[k] = v.clone();
            }
            serde_json::from_value(base).unwrap()
        };
        let s = shape_of(&spec(json!({}))).unwrap();
        assert_eq!(
            (s.kind, s.grain, s.cohort),
            (MetricKind::Level, EstGrain::Day, None)
        );
        let s = shape_of(&spec(json!({"type": "unique", "grain": "week"}))).unwrap();
        assert_eq!((s.kind, s.grain), (MetricKind::Level, EstGrain::Week));
        let s = shape_of(&spec(json!({"type": "mean", "grain": "month"}))).unwrap();
        assert_eq!((s.kind, s.grain), (MetricKind::Pooled, EstGrain::Day));
        let s = shape_of(&spec(json!({
            "type": "retention", "event": null,
            "population": {"anchor": {"event": "signup"}},
            "outcome": {"event": "purchase"},
            "window": {"from": "anchor", "offset": "7d", "length": "1w"},
        })))
        .unwrap();
        assert_eq!(s.kind, MetricKind::Pooled);
        assert_eq!(
            s.cohort,
            Some(CohortWindow {
                offset_days: 7,
                length_days: 7
            })
        );
        let s = shape_of(&spec(json!({
            "type": "conversion", "event": null,
            "population": {"anchor": {"event": "signup"}},
            "outcome": {"event": "purchase"},
            "window": {"from": "anchor", "length": "14d"},
        })))
        .unwrap();
        assert_eq!(
            s.cohort.map(|c| (c.offset_days, c.length_days)),
            Some((0, 14))
        );
        assert!(shape_of(&spec(json!({"type": "quantile"}))).is_err());
    }

    #[test]
    fn seeds_come_from_the_first_eight_bytes_of_the_hash() {
        let h = hash_of(&["a".to_owned()]);
        assert_eq!(h.len(), 64);
        assert_eq!(seed_of(&h), u64::from_str_radix(&h[..16], 16).unwrap());
    }
}
