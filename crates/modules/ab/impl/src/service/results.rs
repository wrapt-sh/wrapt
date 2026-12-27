//! Manual results (plan D23, ABT-FR-23): the engine of `wrapt-ab-stats` over hand-entered
//! counts, stored as a `manual` snapshot in the shape the registry list reads
//! (`stats.primary.{lift, ci_low, ci_high}`).

use std::collections::BTreeMap;

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_ab_api::{
    AbError, ArmResult, ComparisonResult, ExperimentStatus, ExperimentUpdatedV1, FieldChange,
    ManualArm, ManualMetric, ManualResults, MetricDirection, MetricResult, MetricRole, PrimaryStat,
    ResultRefreshedV1, ResultSnapshot, ResultStats, ResultsMode, SnapshotId, SnapshotKind,
};
use wrapt_ab_stats::{
    AnalysisConfig, ArmStats, ENGINE_VERSION, MetricKind, NotComparable, Verdict, compare, holm,
    srm_chi2, verdict,
};
use wrapt_core::{Ctx, FieldError, Timestamp};
use wrapt_db::Tx;

use super::read::{Row, metrics_of, variants_of};
use super::{Service, is_agent, unavailable};

fn bad(pointer: impl Into<String>, message: &str) -> FieldError {
    FieldError::new(pointer, "invalid_value", message)
}

/// An arm of the experiment the counts are checked against.
pub(super) struct ArmSpec {
    pub(super) key: String,
    pub(super) weight: f64,
    pub(super) is_control: bool,
}

/// The snapshot a set of counts gives.
pub(super) struct Analysed {
    pub(super) stats: ResultStats,
    pub(super) srm_p: Option<f64>,
}

fn verdict_name(v: Verdict) -> &'static str {
    match v {
        Verdict::SignificantPositive => "significant_positive",
        Verdict::SignificantNegative => "significant_negative",
        Verdict::Inconclusive => "inconclusive",
    }
}

/// Counts of one arm as `ArmStats`; `None` when the arm's numbers do not fit the metric kind.
#[allow(clippy::cast_precision_loss)]
fn arm_stats(kind: MetricKind, a: &ManualArm) -> ArmStats {
    let (sum, sum_sq) = match kind {
        MetricKind::Conversion => {
            let c = a.conversions.unwrap_or(0) as f64;
            (c, c)
        }
        _ => (a.sum.unwrap_or(0.0), a.sum_sq.unwrap_or(0.0)),
    };
    ArmStats {
        n: a.units,
        sum,
        sum_sq,
        cov: None,
        ratio: None,
    }
}

/// Checks the shape of one metric's arms against the experiment's arms.
fn check_metric(
    i: usize,
    m: &ManualMetric,
    arms: &[ArmSpec],
    errors: &mut Vec<FieldError>,
) -> Option<MetricKind> {
    let base = format!("/metrics/{i}");
    if m.metric.trim().is_empty() || m.metric.chars().count() > 200 {
        errors.push(bad(
            format!("{base}/metric"),
            "Name the metric, up to 200 characters.",
        ));
    }
    let mut seen = Vec::new();
    for (j, a) in m.arms.iter().enumerate() {
        if !arms.iter().any(|v| v.key == a.variant_key) {
            errors.push(bad(
                format!("{base}/arms/{j}/variant_key"),
                "The experiment has no such variant.",
            ));
        } else if seen.contains(&a.variant_key.as_str()) {
            errors.push(bad(
                format!("{base}/arms/{j}/variant_key"),
                "This variant is entered twice.",
            ));
        }
        seen.push(a.variant_key.as_str());
    }
    for v in arms {
        if !m.arms.iter().any(|a| a.variant_key == v.key) {
            errors.push(bad(
                format!("{base}/arms"),
                &format!("Enter the numbers of variant {} too.", v.key),
            ));
        }
    }
    let conversion = m.arms.first().is_some_and(|a| a.conversions.is_some());
    let kind = if conversion {
        MetricKind::Conversion
    } else {
        MetricKind::Mean
    };
    for (j, a) in m.arms.iter().enumerate() {
        let at = format!("{base}/arms/{j}");
        if a.units == 0 {
            errors.push(bad(format!("{at}/units"), "An arm has at least 1 unit."));
        }
        if conversion {
            match a.conversions {
                Some(c) if c <= a.units && a.sum.is_none() && a.sum_sq.is_none() => {}
                Some(c) if c > a.units => errors.push(bad(
                    format!("{at}/conversions"),
                    "Converting units cannot exceed the units.",
                )),
                _ => errors.push(bad(
                    format!("{at}/conversions"),
                    "Give conversions for every arm of a conversion metric, and nothing else.",
                )),
            }
        } else {
            match (a.sum, a.sum_sq, a.conversions) {
                (Some(s), Some(q), None) if s.is_finite() && q.is_finite() && q >= 0.0 => {
                    #[allow(clippy::cast_precision_loss)]
                    if q * (a.units as f64) < s * s * (1.0 - 1e-9) {
                        errors.push(bad(
                            format!("{at}/sum_sq"),
                            "The sum of squares is too small for this sum and these units.",
                        ));
                    }
                }
                _ => errors.push(bad(
                    format!("{at}/sum"),
                    "Give sum and sum_sq for every arm of a mean metric (no conversions).",
                )),
            }
        }
    }
    Some(kind)
}

/// Runs `compare` for every treatment arm of every metric and `srm_chi2` over the primary
/// metric's arm counts. Field errors have `/metrics/<i>/…` pointers.
pub(super) fn analyse(
    input: &ManualResults,
    arms: &[ArmSpec],
    alpha: f64,
    direction_of: &dyn Fn(&str) -> MetricDirection,
) -> Result<Analysed, Vec<FieldError>> {
    let mut errors = Vec::new();
    if input.metrics.is_empty() || input.metrics.len() > 20 {
        errors.push(bad("/metrics", "Enter 1 to 20 metrics."));
    }
    let primaries = input
        .metrics
        .iter()
        .filter(|m| m.role == MetricRole::Primary)
        .count();
    if primaries != 1 {
        errors.push(bad("/metrics", "Exactly one metric is the primary."));
    }
    let mut names: Vec<String> = Vec::new();
    let mut metrics = Vec::new();
    let mut primary = None;
    let mut srm_p = None;
    let control_key = arms
        .iter()
        .find(|v| v.is_control)
        .map_or("A", |v| v.key.as_str());
    for (i, m) in input.metrics.iter().enumerate() {
        let lower = m.metric.trim().to_lowercase();
        if names.contains(&lower) {
            errors.push(bad(
                format!("/metrics/{i}/metric"),
                "This metric is entered twice.",
            ));
        }
        names.push(lower);
        let before = errors.len();
        let Some(kind) = check_metric(i, m, arms, &mut errors) else {
            continue;
        };
        if errors.len() > before {
            continue;
        }
        let of = |key: &str| m.arms.iter().find(|a| a.variant_key == key);
        let Some(control) = of(control_key) else {
            continue;
        };
        let mut cfg = AnalysisConfig::new(kind);
        cfg.alpha = alpha;
        let control_stats = arm_stats(kind, control);
        let mut comparisons = Vec::new();
        for v in arms.iter().filter(|v| !v.is_control) {
            let Some(treat) = of(&v.key) else { continue };
            let mut c = ComparisonResult {
                variant_key: v.key.clone(),
                status: "ok".into(),
                lift: None,
                ci_low: None,
                ci_high: None,
                p_value: None,
                p_adjusted: None,
                absolute: None,
                verdict: None,
                q_value: None,
                guardrail: None,
                chance_to_beat: None,
                small_sample_caveat: false,
            };
            match compare(&control_stats, &arm_stats(kind, treat), &cfg) {
                Ok(e) => {
                    c.lift = Some(e.relative.estimate);
                    c.ci_low = Some(e.relative.ci.0);
                    c.ci_high = Some(e.relative.ci.1);
                    c.p_value = Some(e.relative.p_value);
                    c.absolute = Some(e.absolute.estimate);
                }
                Err(NotComparable::InsufficientData { .. }) => {
                    c.status = "insufficient_data".into();
                }
                Err(NotComparable::NotEstimable(_)) => c.status = "not_estimable".into(),
                Err(NotComparable::InvalidInput(e)) => {
                    errors.push(bad(format!("/metrics/{i}"), &e.to_string()));
                }
            }
            comparisons.push(c);
        }
        // Several treatments: Holm over the p-values that exist.
        let ok: Vec<usize> = (0..comparisons.len())
            .filter(|k| comparisons[*k].p_value.is_some())
            .collect();
        if ok.len() > 1 {
            let ps: Vec<f64> = ok.iter().filter_map(|k| comparisons[*k].p_value).collect();
            if let Ok(adjusted) = holm(&ps) {
                for (k, p) in ok.iter().zip(adjusted) {
                    comparisons[*k].p_adjusted = Some(p);
                }
            }
        }
        for c in &mut comparisons {
            if let (Some(lift), Some(p)) = (c.lift, c.p_adjusted.or(c.p_value)) {
                c.verdict = Some(verdict_name(verdict(lift, p, alpha)).to_owned());
            }
        }
        let mean = |a: &ManualArm| {
            let total = match kind {
                MetricKind::Conversion => a.conversions.unwrap_or(0) as f64,
                _ => a.sum.unwrap_or(0.0),
            };
            if a.units == 0 {
                0.0
            } else {
                total / a.units as f64
            }
        };
        let arm_results: Vec<ArmResult> = arms
            .iter()
            .filter_map(|v| of(&v.key))
            .map(|a| ArmResult {
                variant_key: a.variant_key.clone(),
                units: a.units,
                mean: mean(a),
            })
            .collect();
        if m.role == MetricRole::Primary {
            let direction = direction_of(&m.metric);
            let best = comparisons
                .iter()
                .filter(|c| c.status == "ok")
                .filter_map(|c| Some((c, c.lift?)))
                .max_by(|(_, a), (_, b)| {
                    let order = a.total_cmp(b);
                    if direction == MetricDirection::Decrease {
                        order.reverse()
                    } else {
                        order
                    }
                });
            primary = best.and_then(|(c, lift)| {
                Some(PrimaryStat {
                    metric: m.metric.trim().to_owned(),
                    variant_key: c.variant_key.clone(),
                    lift,
                    ci_low: c.ci_low?,
                    ci_high: c.ci_high?,
                    p_value: c.p_adjusted.or(c.p_value)?,
                    verdict: c.verdict.clone()?,
                })
            });
            let counts: Vec<u64> = arms
                .iter()
                .filter_map(|v| of(&v.key))
                .map(|a| a.units)
                .collect();
            let weights: Vec<f64> = arms.iter().map(|v| v.weight).collect();
            let p = srm_chi2(&counts, &weights);
            srm_p = p.is_finite().then_some(p);
        }
        metrics.push(MetricResult {
            metric: m.metric.trim().to_owned(),
            role: m.role,
            arms: arm_results,
            comparisons,
        });
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    Ok(Analysed {
        stats: ResultStats {
            label: "Manual results".into(),
            primary,
            metrics,
        },
        srm_p,
    })
}

/// A stored snapshot row.
pub(super) struct NewSnapshot<'a> {
    pub(super) row: &'a Row,
    pub(super) kind: SnapshotKind,
    pub(super) decision_grade: bool,
    pub(super) computed_at: Timestamp,
    pub(super) analysed: &'a Analysed,
    pub(super) inputs: &'a Value,
    /// The cutoff of the data; the computation time when absent.
    pub(super) data_through: Option<Timestamp>,
    pub(super) metric_versions: Option<&'a Value>,
    pub(super) query_hash: Option<&'a str>,
}

impl Service {
    /// Inserts a snapshot in the caller's transaction.
    pub(super) async fn insert_snapshot(
        &self,
        tx: &mut Tx,
        s: NewSnapshot<'_>,
    ) -> Result<ResultSnapshot, AbError> {
        let id = Uuid::now_v7();
        let phase = s.row.phase.max(1);
        let stats = serde_json::to_value(&s.analysed.stats).map_err(unavailable)?;
        sqlx::query(
            "INSERT INTO experiments.result_snapshot (id, experiment_id, phase, computed_at,
                data_through, kind, stats, inputs, srm_p, engine_version, decision_grade,
                metric_versions, query_hash)
             VALUES ($1, $2, $3, $4, COALESCE($11, $4), $5, $6, $7, $8, $9, $10, $12, $13)",
        )
        .bind(id)
        .bind(s.row.id)
        .bind(phase)
        .bind(s.computed_at)
        .bind(s.kind.as_str())
        .bind(&stats)
        .bind(s.inputs)
        .bind(s.analysed.srm_p)
        .bind(ENGINE_VERSION)
        .bind(s.decision_grade)
        .bind(s.data_through)
        .bind(s.metric_versions)
        .bind(s.query_hash)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
        Ok(ResultSnapshot {
            id: SnapshotId::from_uuid(id),
            kind: s.kind,
            phase,
            computed_at: s.computed_at,
            decision_grade: s.decision_grade,
            srm_p: s.analysed.srm_p,
            stats: s.analysed.stats.clone(),
        })
    }

    pub(crate) async fn put_manual_results(
        &self,
        cx: &Ctx,
        key: &str,
        input: ManualResults,
    ) -> Result<ResultSnapshot, AbError> {
        if !self
            .deps
            .settings
            .is_on(&crate::settings::ENABLED, cx.principal())
        {
            return Err(AbError::Disabled);
        }
        if is_agent(cx) {
            return Err(AbError::Forbidden);
        }
        let (which, seen) = self.pre(cx, key).await?;
        self.owner_or_reviewer(cx, &seen)?;
        let (mut tx, row) = self.lock(cx, &which, None).await?;
        let allowed = row.status == ExperimentStatus::Stopped
            || (row.status == ExperimentStatus::Running && row.results_mode == ResultsMode::Manual);
        if !allowed {
            return Err(AbError::Conflict { existing: None });
        }
        let variants: Vec<ArmSpec> = variants_of(&mut tx, row.id)
            .await?
            .into_iter()
            .map(|v| ArmSpec {
                key: v.key,
                weight: v.weight,
                is_control: v.is_control,
            })
            .collect();
        let attached = metrics_of(&mut tx, row.id).await?;
        let directions: BTreeMap<String, MetricDirection> = attached
            .iter()
            .flat_map(|m| {
                [
                    Some(m.name.to_lowercase()),
                    m.key.as_ref().map(|k| k.to_lowercase()),
                ]
                .into_iter()
                .flatten()
                .map(|n| (n, m.direction))
                .collect::<Vec<_>>()
            })
            .collect();
        let direction_of = |name: &str| {
            directions
                .get(&name.trim().to_lowercase())
                .copied()
                .unwrap_or(MetricDirection::Increase)
        };
        let analysed =
            analyse(&input, &variants, row.alpha, &direction_of).map_err(AbError::Invalid)?;
        let inputs = serde_json::to_value(&input).map_err(unavailable)?;
        let snapshot = self
            .insert_snapshot(
                &mut tx,
                NewSnapshot {
                    row: &row,
                    kind: SnapshotKind::Manual,
                    // The entry on a stopped test is its final analysis; on a running one it is
                    // an interim look.
                    decision_grade: row.status == ExperimentStatus::Stopped,
                    computed_at: cx.now(),
                    analysed: &analysed,
                    inputs: &inputs,
                    data_through: None,
                    metric_versions: None,
                    query_hash: None,
                },
            )
            .await?;
        let version = self.touch(&mut tx, cx, &row).await?;
        let mut changes = BTreeMap::new();
        changes.insert(
            "manual_results".to_owned(),
            FieldChange {
                from: Value::Null,
                to: json!(snapshot.id.as_uuid()),
            },
        );
        self.emit(
            &mut tx,
            "ab.experiment.updated",
            &row,
            version,
            &ExperimentUpdatedV1 { changes },
        )
        .await?;
        self.emit(
            &mut tx,
            "ab.result.refreshed",
            &row,
            version,
            &ResultRefreshedV1 {
                kind: SnapshotKind::Manual,
                phase: snapshot.phase,
                decision_grade: snapshot.decision_grade,
            },
        )
        .await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(snapshot)
    }
}
