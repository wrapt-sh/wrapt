//! Metric snapshots through C3 (plan D20, ADR-0072): the sums of the metric source go through
//! `wrapt-ab-stats` into a stored snapshot with its verdicts, multiple-comparison corrections
//! and guardrail states; a guardrail breach opens an alert and, when the owner asked for it,
//! stops the experiment.

use std::collections::BTreeMap;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use wrapt_ab_api::{
    AbError, AlertKind, AlertOpenedV1, ArmResult, ComparisonResult, ExperimentStatus,
    MetricCapping, MetricDirection, MetricResult, MetricRole, PrimaryStat, ResultRefreshedV1,
    ResultStats, ResultsMode, SnapshotKind, StopReason,
};
use wrapt_ab_stats::{
    AnalysisConfig, AnalysisMode, ArmStats, Direction, ENGINE_VERSION, GuardrailStatus, MetricKind,
    NotComparable, Verdict, benjamini_hochberg, compare, confidence_sequence, guardrail_status,
    holm, srm_chi2, verdict,
};
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;

use super::health::recipients_of;
use super::read::{Row, metrics_of, variants_of};
use super::results::{Analysed, ArmSpec, NewSnapshot};
use super::{Service, unavailable};
use crate::ports::{ArmSums, Capping, DEFAULT_CAPPING, ExposureCounts, MetricInfo};
use crate::settings::{DEFAULTS, SHOW_CHANCE_TO_BEAT};
use crate::{ExposureSpec, UnitValuesSql, exposed_units};

/// Below this many units in an arm the relative p-value of a capped revenue-like metric is
/// slightly liberal (DT8, ADR-0072 as-built note).
const SMALL_SAMPLE_UNITS: u64 = 5_000;
/// The pre-period of the CUPED covariate (ADR-0072 section 3).
const PRE_WINDOW: &str = "14d";

/// The metric kind a catalog metric type is analysed as.
pub(super) fn kind_of(metric_type: &str) -> MetricKind {
    match metric_type {
        "proportion" | "conversion" | "unique" | "retention" => MetricKind::Conversion,
        "ratio" => MetricKind::Ratio,
        _ => MetricKind::Mean,
    }
}

/// Revenue-like: a continuous, heavy-tailed number per unit (capped by default).
fn revenue_like(metric_type: &str) -> bool {
    matches!(metric_type, "sum" | "mean" | "ratio")
}

/// The cap of a metric: binary metrics are never capped; otherwise the metric's `capping`
/// override, else the 99th percentile of the positive values.
fn capping_of(kind: MetricKind, stored: Option<MetricCapping>) -> Option<Capping> {
    if kind == MetricKind::Conversion {
        return None;
    }
    match stored {
        None => Some(DEFAULT_CAPPING),
        Some(MetricCapping::None) => None,
        Some(MetricCapping::Percentile(p)) => Some(Capping::Percentile(p)),
        Some(MetricCapping::Value(x)) => Some(Capping::Value(x)),
    }
}

/// One metric's sums, with what is needed to name and analyse them.
pub(super) struct Run {
    pub(super) name: String,
    pub(super) key: String,
    pub(super) version: i64,
    pub(super) role: MetricRole,
    pub(super) direction: MetricDirection,
    pub(super) kind: MetricKind,
    pub(super) revenue_like: bool,
    pub(super) arms: Vec<ArmSums>,
    pub(super) query_hash: String,
    /// The margin of a guardrail, from the metric row.
    pub(super) ni_margin: Option<f64>,
    /// The metric's capping override (absent: the default); the cap actually applied is in the
    /// arms' `cap`.
    pub(super) capping: Option<MetricCapping>,
}

/// How a snapshot is analysed.
pub(super) struct Cfg<'a> {
    pub(super) variants: &'a [ArmSpec],
    pub(super) alpha: f64,
    pub(super) margin: f64,
    pub(super) show_chance: bool,
    /// The planned total units (both arms), the tuning size of the sequences.
    pub(super) n_star: u64,
    pub(super) sequential: bool,
    pub(super) cuped: bool,
    /// Whether this is the decision-grade snapshot: only it carries verdicts and uses the fixed
    /// one-sided bound for guardrails.
    pub(super) grade: bool,
    /// The verdicts of the frozen decision-grade snapshot, repeated by later ones for the same
    /// metric and treatment only: (metric name, variant key, verdict).
    pub(super) frozen_verdicts: Vec<(String, String, String)>,
    pub(super) label: String,
}

/// A guardrail that is not within its margin.
pub(super) struct Finding {
    pub(super) metric: String,
    pub(super) variant: String,
    pub(super) status: GuardrailStatus,
    pub(super) bounds: (f64, f64),
}

pub(super) struct Outcome {
    pub(super) analysed: Analysed,
    pub(super) findings: Vec<Finding>,
    /// θ per metric key and treatment arm, for the stored inputs.
    pub(super) thetas: BTreeMap<String, BTreeMap<String, f64>>,
}

fn verdict_name(v: Verdict) -> &'static str {
    match v {
        Verdict::SignificantPositive => "significant_positive",
        Verdict::SignificantNegative => "significant_negative",
        Verdict::Inconclusive => "inconclusive",
    }
}

fn status_name(s: GuardrailStatus) -> &'static str {
    match s {
        GuardrailStatus::Pass => "pass",
        GuardrailStatus::AtRisk => "at_risk",
        GuardrailStatus::Breached => "breached",
    }
}

fn severity(s: GuardrailStatus) -> u8 {
    match s {
        GuardrailStatus::Pass => 0,
        GuardrailStatus::AtRisk => 1,
        GuardrailStatus::Breached => 2,
    }
}

/// The mean of an arm: the ratio of the sums for a ratio metric.
#[allow(clippy::cast_precision_loss)]
fn arm_mean(a: &ArmStats) -> f64 {
    match &a.ratio {
        Some(r) if r.den_sum != 0.0 => a.sum / r.den_sum,
        Some(_) => 0.0,
        None if a.n == 0 => 0.0,
        None => a.sum / a.n as f64,
    }
}

/// The weights-positive arms of the experiment.
fn live(variants: &[ArmSpec]) -> impl Iterator<Item = &ArmSpec> {
    variants.iter().filter(|v| v.weight > 0.0)
}

/// Whether every live arm of the primary metric has reached `planned` units.
pub(super) fn reached(runs: &[Run], variants: &[ArmSpec], planned: Option<i64>) -> bool {
    let Some(planned) = planned
        .and_then(|p| u64::try_from(p).ok())
        .filter(|p| *p > 0)
    else {
        return false;
    };
    let Some(primary) = runs.iter().find(|r| r.role == MetricRole::Primary) else {
        return false;
    };
    live(variants).all(|v| {
        primary
            .arms
            .iter()
            .find(|a| a.arm == v.key)
            .is_some_and(|a| a.stats.n >= planned)
    })
}

/// The verdicts a frozen decision-grade snapshot assigned, with the metric and treatment each
/// belongs to. Reads the per-comparison verdicts; a snapshot stored before they were kept per
/// treatment has only `primary.verdict`, which belongs to `primary.variant_key`.
fn frozen_verdicts_of(stats: &Value) -> Vec<(String, String, String)> {
    let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
    let mut out = Vec::new();
    for m in stats
        .get("metrics")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(name) = text(m, "metric") else {
            continue;
        };
        for c in m
            .get("comparisons")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let (Some(variant), Some(verdict)) = (text(c, "variant_key"), text(c, "verdict")) {
                out.push((name.clone(), variant, verdict));
            }
        }
    }
    if let Some(p) = stats.get("primary")
        && let (Some(name), Some(variant), Some(verdict)) = (
            text(p, "metric"),
            text(p, "variant_key"),
            text(p, "verdict"),
        )
        && !out.iter().any(|(m, v, _)| *m == name && *v == variant)
    {
        out.push((name, variant, verdict));
    }
    out
}

/// Runs the engine over every metric of the snapshot.
#[allow(clippy::too_many_lines, clippy::cast_precision_loss)]
pub(super) fn analyse_runs(runs: &[Run], cfg: &Cfg<'_>) -> Outcome {
    let control_key = cfg
        .variants
        .iter()
        .find(|v| v.is_control)
        .map_or("A", |v| v.key.as_str());
    let mut metrics = Vec::new();
    let mut findings = Vec::new();
    let mut thetas: BTreeMap<String, BTreeMap<String, f64>> = BTreeMap::new();
    let mut primary: Option<PrimaryStat> = None;
    let mut srm_p = None;
    // (metric index, comparison index) of the secondary family.
    let mut family: Vec<(usize, usize)> = Vec::new();

    for run in runs {
        let of = |key: &str| run.arms.iter().find(|a| a.arm == key).map(|a| &a.stats);
        let control = of(control_key);
        let mut comparisons = Vec::new();
        for v in cfg.variants.iter().filter(|v| !v.is_control) {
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
            let (Some(control), Some(treat)) = (control, of(&v.key)) else {
                c.status = "insufficient_data".into();
                comparisons.push(c);
                continue;
            };
            let mut acfg = AnalysisConfig::new(run.kind);
            acfg.alpha = cfg.alpha;
            acfg.cuped = cfg.cuped && control.cov.is_some() && treat.cov.is_some();
            if cfg.sequential && run.role == MetricRole::Primary {
                acfg.mode = AnalysisMode::Sequential {
                    n_star: cfg.n_star.max(1),
                };
            }
            match compare(control, treat, &acfg) {
                Ok(e) => {
                    c.lift = Some(e.relative.estimate);
                    c.ci_low = Some(e.relative.ci.0);
                    c.ci_high = Some(e.relative.ci.1);
                    c.p_value = Some(e.relative.p_value);
                    c.absolute = Some(e.absolute.estimate);
                    if cfg.show_chance {
                        c.chance_to_beat = Some(e.relative.chance_to_beat_control);
                    }
                    c.small_sample_caveat = run.revenue_like
                        && run.kind != MetricKind::Conversion
                        && control.n.min(treat.n) < SMALL_SAMPLE_UNITS;
                    if let Some(theta) = e.theta {
                        thetas
                            .entry(run.key.clone())
                            .or_default()
                            .insert(v.key.clone(), theta);
                    }
                    if run.role == MetricRole::Guardrail {
                        let t = control.n + treat.n;
                        let interval = if cfg.grade {
                            e.relative.one_sided.unwrap_or(e.relative.ci)
                        } else {
                            #[allow(clippy::cast_precision_loss)]
                            let sd = e.relative.se * (t as f64).sqrt();
                            confidence_sequence(
                                e.relative.estimate,
                                sd,
                                t,
                                cfg.n_star.max(t),
                                cfg.alpha,
                            )
                        };
                        let direction = match run.direction {
                            MetricDirection::Increase => Direction::HigherIsBetter,
                            MetricDirection::Decrease => Direction::LowerIsBetter,
                        };
                        if let Ok(status) = guardrail_status(
                            interval,
                            direction,
                            run.ni_margin.unwrap_or(cfg.margin),
                        ) {
                            c.guardrail = Some(status_name(status).to_owned());
                            if status != GuardrailStatus::Pass {
                                findings.push(Finding {
                                    metric: run.name.clone(),
                                    variant: v.key.clone(),
                                    status,
                                    bounds: interval,
                                });
                            }
                        }
                    }
                }
                Err(NotComparable::InsufficientData { .. }) => {
                    c.status = "insufficient_data".into();
                }
                Err(NotComparable::NotEstimable(_) | NotComparable::InvalidInput(_)) => {
                    c.status = "not_estimable".into();
                }
            }
            comparisons.push(c);
        }
        // Several treatments on the primary: Holm over the p-values that exist.
        let ok: Vec<usize> = (0..comparisons.len())
            .filter(|k| comparisons[*k].p_value.is_some())
            .collect();
        if run.role == MetricRole::Primary && ok.len() > 1 {
            let ps: Vec<f64> = ok.iter().filter_map(|k| comparisons[*k].p_value).collect();
            if let Ok(adjusted) = holm(&ps) {
                for (k, p) in ok.iter().zip(adjusted) {
                    comparisons[*k].p_adjusted = Some(p);
                }
            }
        }
        if run.role == MetricRole::Primary && cfg.grade {
            for c in &mut comparisons {
                if let (Some(lift), Some(p)) = (c.lift, c.p_adjusted.or(c.p_value)) {
                    c.verdict = Some(verdict_name(verdict(lift, p, cfg.alpha)).to_owned());
                }
            }
        } else if run.role == MetricRole::Primary {
            // After the decision-grade result: each treatment repeats its own frozen verdict.
            for c in &mut comparisons {
                c.verdict = cfg
                    .frozen_verdicts
                    .iter()
                    .find(|(m, v, _)| *m == run.name && *v == c.variant_key)
                    .map(|(_, _, verdict)| verdict.clone());
            }
        }
        if run.role == MetricRole::Secondary {
            for k in &ok {
                family.push((metrics.len(), *k));
            }
        }
        if run.role == MetricRole::Primary {
            let best = comparisons
                .iter()
                .filter(|c| c.status == "ok")
                .filter_map(|c| Some((c, c.lift?)))
                .max_by(|(_, a), (_, b)| {
                    let order = a.total_cmp(b);
                    if run.direction == MetricDirection::Decrease {
                        order.reverse()
                    } else {
                        order
                    }
                });
            primary = best.and_then(|(c, lift)| {
                Some(PrimaryStat {
                    metric: run.name.clone(),
                    variant_key: c.variant_key.clone(),
                    lift,
                    ci_low: c.ci_low?,
                    ci_high: c.ci_high?,
                    p_value: c.p_adjusted.or(c.p_value)?,
                    verdict: c.verdict.clone().unwrap_or_else(|| "interim".to_owned()),
                })
            });
            let counts: Vec<u64> = live(cfg.variants)
                .map(|v| of(&v.key).map_or(0, |a| a.n))
                .collect();
            let weights: Vec<f64> = live(cfg.variants).map(|v| v.weight).collect();
            let p = srm_chi2(&counts, &weights);
            srm_p = p.is_finite().then_some(p);
        }
        let arm_results: Vec<ArmResult> = cfg
            .variants
            .iter()
            .filter_map(|v| {
                of(&v.key).map(|a| ArmResult {
                    variant_key: v.key.clone(),
                    units: a.n,
                    mean: arm_mean(a),
                })
            })
            .collect();
        metrics.push(MetricResult {
            metric: run.name.clone(),
            role: run.role,
            arms: arm_results,
            comparisons,
        });
    }
    // Benjamini-Hochberg q-values within the family of secondary metrics.
    if !family.is_empty() {
        let ps: Vec<f64> = family
            .iter()
            .filter_map(|(m, c)| metrics[*m].comparisons[*c].p_value)
            .collect();
        if let Ok(qs) = benjamini_hochberg(&ps) {
            for ((m, c), q) in family.iter().zip(qs) {
                metrics[*m].comparisons[*c].q_value = Some(q);
            }
        }
    }
    Outcome {
        analysed: Analysed {
            stats: ResultStats {
                label: cfg.label.clone(),
                primary,
                metrics,
            },
            srm_p,
        },
        findings,
        thetas,
    }
}

fn hash_of(values: &UnitValuesSql, cap: Option<Capping>, ratio: bool, cuped: bool) -> String {
    let mut h = Sha256::new();
    h.update(values.sql.as_bytes());
    h.update(b"\n");
    h.update(format!("{:?}", values.params).as_bytes());
    h.update(b"\n");
    h.update(format!("{cap:?} {ratio} {cuped}").as_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn micros_before(a: Timestamp, b: Timestamp) -> Timestamp {
    if a <= b { a } else { b }
}

impl Service {
    /// The metric results of a health run (plan D20): one snapshot of the current phase, written
    /// in the run's transaction. Does nothing for hand-entered experiments, experiments without
    /// catalog metrics, or while the metric store is not wired.
    pub(super) async fn snapshot_metrics(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &Row,
        as_of: Timestamp,
        trigger: SnapshotKind,
    ) -> Result<(), AbError> {
        if row.results_mode != ResultsMode::Automatic {
            return Ok(());
        }
        let attached: Vec<_> = metrics_of(tx, row.id)
            .await?
            .into_iter()
            .filter(|m| m.key.is_some() && m.version.is_some())
            .collect();
        if attached.is_empty() {
            return Ok(());
        }
        let phase = row.phase.max(1);
        // A frozen final snapshot is never replaced.
        if trigger == SnapshotKind::Final {
            let done: Option<i32> = sqlx::query_scalar(
                "SELECT 1 FROM experiments.result_snapshot
                 WHERE experiment_id = $1 AND phase = $2 AND kind = 'final' LIMIT 1",
            )
            .bind(row.id)
            .bind(phase)
            .fetch_optional(&mut **tx)
            .await
            .map_err(unavailable)?;
            if done.is_some() {
                return Ok(());
            }
        }
        let variants: Vec<ArmSpec> = variants_of(tx, row.id)
            .await?
            .into_iter()
            .map(|v| ArmSpec {
                key: v.key,
                weight: v.weight,
                is_control: v.is_control,
            })
            .collect();

        // The queries.
        let database = self.deps.metrics.experiments_database();
        let mut runs = Vec::new();
        let mut through = as_of;
        for m in &attached {
            let (Some(key), Some(version)) = (m.key.clone(), m.version) else {
                continue;
            };
            let info: MetricInfo = self.deps.metrics.metric(cx, &key, version).await?;
            let kind = kind_of(&info.metric_type);
            let cap = capping_of(kind, m.capping);
            let ratio = kind == MetricKind::Ratio;
            let exposures: ExposureSpec =
                exposed_units(&database, &row.key(), phase, row.unit_type, as_of);
            let values = self
                .deps
                .metrics
                .unit_values(
                    cx,
                    &info,
                    row.unit_type,
                    exposures,
                    None,
                    row.cuped.then(|| PRE_WINDOW.to_owned()),
                )
                .await?;
            let arms = self
                .deps
                .metrics
                .arm_sums(cx, &values, cap, ratio, row.cuped)
                .await?;
            through = micros_before(through, values.data_through);
            runs.push(Run {
                name: m.name.clone(),
                key,
                version,
                role: m.role,
                direction: m.direction,
                kind,
                revenue_like: revenue_like(&info.metric_type),
                query_hash: hash_of(&values, cap, ratio, row.cuped),
                ni_margin: m.ni_margin,
                capping: m.capping,
                arms,
            });
        }

        // The decision-grade snapshot is the first look at the plan, and only one.
        let frozen: Option<Value> = sqlx::query_scalar(
            "SELECT stats FROM experiments.result_snapshot
             WHERE experiment_id = $1 AND phase = $2 AND decision_grade AND kind <> 'manual'
             ORDER BY computed_at, id LIMIT 1",
        )
        .bind(row.id)
        .bind(phase)
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?;
        let frozen_verdicts = frozen.as_ref().map(frozen_verdicts_of).unwrap_or_default();
        let grade = frozen.is_none()
            && trigger != SnapshotKind::OnDemand
            && reached(&runs, &variants, row.planned_units_per_arm);
        let defaults = self.deps.settings.get(&DEFAULTS);
        let base = if grade {
            "Decision-grade"
        } else if frozen.is_some() {
            "After the decision-grade result"
        } else {
            "Interim"
        };
        let label = if trigger == SnapshotKind::Final {
            format!("Final: {base}")
        } else {
            base.to_owned()
        };
        let planned_total = u64::try_from(row.planned_units_per_arm.unwrap_or(0).max(0))
            .unwrap_or(0)
            .saturating_mul(variants.iter().filter(|v| v.weight > 0.0).count() as u64);
        let cfg = Cfg {
            variants: &variants,
            alpha: row.alpha,
            margin: defaults.ni_margin,
            show_chance: self.deps.settings.get(&SHOW_CHANCE_TO_BEAT),
            n_star: planned_total,
            sequential: row.analysis_mode == wrapt_ab_api::AnalysisMode::Sequential,
            cuped: row.cuped,
            grade,
            frozen_verdicts,
            label,
        };
        let outcome = analyse_runs(&runs, &cfg);

        // The running minimum of the SRM p-value across the experiment's snapshots.
        let previous_min: Option<f64> = sqlx::query_scalar(
            "SELECT min(srm_p) FROM experiments.result_snapshot WHERE experiment_id = $1",
        )
        .bind(row.id)
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)?;
        let srm_p_min = match (previous_min, outcome.analysed.srm_p) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };

        let mut input_metrics = serde_json::Map::new();
        let mut versions = serde_json::Map::new();
        let mut hashes = Sha256::new();
        for r in &runs {
            let arms: serde_json::Map<String, Value> = r
                .arms
                .iter()
                .map(|a| {
                    Ok((
                        a.arm.clone(),
                        serde_json::to_value(&a.stats).map_err(unavailable)?,
                    ))
                })
                .collect::<Result<_, AbError>>()?;
            let cap = r.arms.iter().find_map(|a| a.cap);
            input_metrics.insert(
                r.key.clone(),
                json!({
                    "version": r.version,
                    "query_hash": r.query_hash,
                    "cap": cap,
                    "capping": r.capping,
                    "ni_margin": r.ni_margin,
                    "theta": outcome.thetas.get(&r.key),
                    "arms": arms,
                }),
            );
            versions.insert(r.key.clone(), json!(r.version));
            hashes.update(r.query_hash.as_bytes());
        }
        let query_hash: String = hashes
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let inputs = json!({
            "as_of": as_of,
            "engine_version": ENGINE_VERSION,
            "planned_units_per_arm": row.planned_units_per_arm,
            "cuped": row.cuped,
            "srm_p_min": srm_p_min,
            "metrics": input_metrics,
        });
        let versions = Value::Object(versions);
        let kind = match trigger {
            SnapshotKind::Final => SnapshotKind::Final,
            SnapshotKind::OnDemand => SnapshotKind::OnDemand,
            _ => SnapshotKind::Scheduled,
        };
        let snapshot = self
            .insert_snapshot(
                tx,
                NewSnapshot {
                    row,
                    kind,
                    decision_grade: grade,
                    computed_at: cx.now(),
                    analysed: &outcome.analysed,
                    inputs: &inputs,
                    data_through: Some(through),
                    metric_versions: Some(&versions),
                    query_hash: Some(&query_hash),
                },
            )
            .await?;
        self.emit(
            tx,
            "ab.result.refreshed",
            row,
            row.version,
            &ResultRefreshedV1 {
                kind: snapshot.kind,
                phase: snapshot.phase,
                decision_grade: snapshot.decision_grade,
            },
        )
        .await?;

        if trigger != SnapshotKind::Final && row.status == ExperimentStatus::Running {
            self.guardrails(tx, cx, row, &outcome.findings).await?;
        }
        Ok(())
    }

    /// Opens the guardrail alert (once; an acknowledged one is not raised again) and, on a
    /// breach with `auto_stop_on_breach`, stops the experiment through the usual stop path,
    /// which turns its flag rule into a force rule on the control.
    async fn guardrails(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &Row,
        findings: &[Finding],
    ) -> Result<(), AbError> {
        let Some(worst) = findings.iter().max_by_key(|f| severity(f.status)) else {
            return Ok(());
        };
        let open: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM experiments.alert
             WHERE experiment_id = $1 AND kind = 'guardrail' AND resolved_at IS NULL",
        )
        .bind(row.id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?;
        let acknowledged: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM experiments.alert
                            WHERE experiment_id = $1 AND kind = 'guardrail' AND ack_at IS NOT NULL)",
        )
        .bind(row.id)
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)?;
        if open.is_none() && !acknowledged {
            let id = Uuid::now_v7();
            let detail = json!({
                "metric": worst.metric,
                "variant": worst.variant,
                "status": status_name(worst.status),
                "lower": worst.bounds.0,
                "upper": worst.bounds.1,
                "findings": findings.iter().map(|f| json!({
                    "metric": f.metric, "variant": f.variant, "status": status_name(f.status),
                })).collect::<Vec<_>>(),
            });
            sqlx::query(
                "INSERT INTO experiments.alert (id, experiment_id, kind, opened_at, detail)
                 VALUES ($1, $2, 'guardrail', $3, $4)",
            )
            .bind(id)
            .bind(row.id)
            .bind(self.deps.clock.now())
            .bind(&detail)
            .execute(&mut **tx)
            .await
            .map_err(unavailable)?;
            let reviewers = self.reviewer_group().await?;
            self.emit(
                tx,
                "ab.alert.opened",
                row,
                row.version,
                &AlertOpenedV1 {
                    kind: AlertKind::Guardrail,
                    alert_id: id,
                    recipients: recipients_of(AlertKind::Guardrail, row.owner_id, &reviewers),
                    forecast_at: None,
                },
            )
            .await?;
        }
        if worst.status == GuardrailStatus::Breached {
            let auto: bool = sqlx::query_scalar(
                "SELECT auto_stop_on_breach FROM experiments.experiment WHERE id = $1",
            )
            .bind(row.id)
            .fetch_one(&mut **tx)
            .await
            .map_err(unavailable)?;
            if auto {
                let mut stopping = row.clone();
                self.do_stop(
                    tx,
                    cx,
                    &mut stopping,
                    StopReason::Guardrail,
                    Some(format!(
                        "Guardrail {} breached its margin on variant {}",
                        worst.metric, worst.variant
                    )),
                )
                .await?;
            }
        }
        Ok(())
    }

    /// `analytics.metric.versioned`: every experiment that pins an older version of that metric
    /// gets the newer version noted (the "metric version changed" banner); its results stay on
    /// the pinned version. Idempotent: a stale or repeated event changes nothing.
    pub(crate) async fn apply_metric_versioned(
        &self,
        tx: &mut Tx,
        payload: &Value,
    ) -> Result<(), AbError> {
        let (Some(key), Some(version)) = (
            payload.get("key").and_then(Value::as_str),
            payload.get("version").and_then(Value::as_i64),
        ) else {
            return Ok(());
        };
        sqlx::query(
            "UPDATE experiments.experiment_metric m SET newer_version = $2
             FROM experiments.experiment e
             WHERE m.experiment_id = e.id AND e.deleted_at IS NULL
               AND m.metric_key = $1 AND m.metric_version < $2
               AND (m.newer_version IS NULL OR m.newer_version < $2)",
        )
        .bind(key)
        .bind(version)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
        Ok(())
    }

    /// The hook of the health run. Scheduled and on-demand runs log a failure (or skip quietly
    /// while the metric store is unavailable) and leave it to the next run. The final run is
    /// the only look at the stopped experiment (sweeps and manual refreshes exclude it), so any
    /// failure, a temporary `MetricsUnavailable` included, fails the job and the job queue
    /// retries it. The port cannot tell "not configured" from an outage, so that case is
    /// retried too, up to the job's attempts.
    pub(super) async fn refresh_metric_results(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &Row,
        as_of: Timestamp,
        trigger: SnapshotKind,
        _counts: Option<&ExposureCounts>,
    ) -> Result<(), AbError> {
        match self.snapshot_metrics(tx, cx, row, as_of, trigger).await {
            Ok(()) => Ok(()),
            Err(AbError::MetricsUnavailable) if trigger != SnapshotKind::Final => Ok(()),
            Err(e) if trigger == SnapshotKind::Final => Err(e),
            Err(e) => {
                tracing::warn!(experiment = %row.id, error = %e, "ab metric snapshot failed");
                Ok(())
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn arm(key: &str, n: u64, converted: f64) -> ArmSums {
        ArmSums {
            arm: key.into(),
            stats: ArmStats {
                n,
                sum: converted,
                sum_sq: converted,
                cov: None,
                ratio: None,
            },
            cap: None,
        }
    }

    fn spec(key: &str, is_control: bool) -> ArmSpec {
        ArmSpec {
            key: key.into(),
            weight: 1.0 / 3.0,
            is_control,
        }
    }

    fn run(arms: Vec<ArmSums>) -> Run {
        Run {
            name: "Signup rate".into(),
            key: "signup-rate".into(),
            version: 1,
            role: MetricRole::Primary,
            direction: MetricDirection::Increase,
            kind: MetricKind::Conversion,
            revenue_like: false,
            arms,
            query_hash: String::new(),
            ni_margin: None,
            capping: None,
        }
    }

    /// A2-2: B earned a decision-grade verdict earlier; a later snapshot where C has the larger
    /// but inconclusive lift must not label C with B's verdict, and B stays identifiable.
    #[test]
    fn a_frozen_verdict_never_moves_to_another_arm() {
        let variants = [spec("A", true), spec("B", false), spec("C", false)];
        let later = run(vec![
            arm("A", 100, 10.0),
            arm("B", 100, 14.0),
            arm("C", 100, 16.0),
        ]);
        let cfg = Cfg {
            variants: &variants,
            alpha: 0.05,
            margin: 0.0,
            show_chance: false,
            n_star: 300,
            sequential: false,
            cuped: false,
            grade: false,
            frozen_verdicts: vec![(
                "Signup rate".into(),
                "B".into(),
                "significant_positive".into(),
            )],
            label: "After the decision-grade result".into(),
        };
        let out = analyse_runs(&[later], &cfg);
        let primary = out.analysed.stats.primary.unwrap();
        assert_eq!(primary.variant_key, "C", "C has the largest lift");
        assert_ne!(
            primary.verdict, "significant_positive",
            "C must not inherit B's verdict"
        );
        let cmp = &out.analysed.stats.metrics[0].comparisons;
        let b = cmp.iter().find(|c| c.variant_key == "B").unwrap();
        assert_eq!(
            b.verdict.as_deref(),
            Some("significant_positive"),
            "B's frozen result stays identifiable"
        );
    }

    #[test]
    fn frozen_verdicts_are_read_per_treatment_and_from_the_old_primary_only_shape() {
        let new = json!({
            "primary": {"metric": "Signup rate", "variant_key": "C", "verdict": "interim"},
            "metrics": [{"metric": "Signup rate", "comparisons": [
                {"variant_key": "B", "verdict": "significant_positive"},
                {"variant_key": "C", "verdict": "inconclusive"}
            ]}]
        });
        let got = frozen_verdicts_of(&new);
        assert!(got.contains(&(
            "Signup rate".into(),
            "B".into(),
            "significant_positive".into()
        )));
        assert!(got.contains(&("Signup rate".into(), "C".into(), "inconclusive".into())));
        let old = json!({"primary": {"metric": "Signup rate", "variant_key": "B", "verdict": "significant_positive"}});
        assert_eq!(
            frozen_verdicts_of(&old),
            vec![(
                "Signup rate".into(),
                "B".into(),
                "significant_positive".into()
            )]
        );
    }
}
