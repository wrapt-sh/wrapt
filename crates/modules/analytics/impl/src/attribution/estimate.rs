//! The readout estimator (ADR-0069 §2, plan DT6 D4, D4a): a pure, deterministic pre/post
//! estimate of a change's effect on a metric. No I/O: the readout service fetches the buckets
//! (C3 `query_metric` points), the confounders and the traffic-mix shares, and this module turns
//! them into an [`ImpactReadout`].
//!
//! Rules, in short: whole buckets only (the change bucket is always dropped); pre and post are
//! 28 days (4 weeks) each; `complete = false` buckets never count; a cohort bucket counts only
//! once `bucket_end + offset + length` is within the window's bound; the interval is a stratified
//! bootstrap of 2,000 resamples seeded from the input, so equal inputs give equal outputs.

use std::collections::BTreeMap;

use rand::rngs::StdRng;
use rand::{Rng as _, SeedableRng as _};
use uuid::Uuid;
use wrapt_analytics_api::{AnnotationKind, Confounder, ImpactReadout, ImpactStatus, ImpactWindow};
use wrapt_core::Timestamp;

/// The method label every readout carries.
pub const METHOD: &str = "pre/post (observational)";
/// Bootstrap resamples.
pub const RESAMPLES: usize = 2_000;
/// A traffic-mix share must move by more than this (a fraction) to raise a flag.
pub const MIX_SHIFT: f64 = 0.05;

const DAY: i64 = 86_400;
const WEEK: i64 = 7 * DAY;
const WINDOW: i64 = 4 * WEEK;
const TREND_SPAN: i64 = 8 * WEEK;
const MIN_PRE_DAYS: usize = 21;
const MIN_POST_DAYS: usize = 14;
const MIN_PRE_WEEKS: usize = 3;
const MIN_POST_WEEKS: usize = 2;
const MIN_DENOMINATOR: f64 = 200.0;
const FINAL_GRACE: i64 = 7 * DAY;
/// Below this a trend estimate counts as zero when comparing signs.
const SIGN_EPS: f64 = 1e-12;

/// How a window's value is built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetricKind {
    /// Σnumerator / Σdenominator (`ratio`, `conversion`, `retention`, `mean`).
    Pooled,
    /// The mean bucket value (`count`, `unique`, `sum`).
    Level,
}

/// The bucket size of the series.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grain {
    /// UTC days.
    Day,
    /// Calendar weeks starting on Monday (UTC).
    Week,
}

/// A cohort metric's window after the anchor bucket (from the metric spec).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CohortWindow {
    /// Days from the anchor to the start of the measured window.
    pub offset_days: u32,
    /// Length of the measured window in days.
    pub length_days: u32,
}

/// One bucket of the series (a C3 point).
#[derive(Debug, Clone, PartialEq)]
pub struct Bucket {
    /// Bucket start (UTC day or Monday-start week).
    pub start: Timestamp,
    /// The numerator (pooled metrics).
    pub numerator: f64,
    /// The denominator (pooled metrics).
    pub denominator: f64,
    /// The bucket's value (level metrics).
    pub value: f64,
    /// False while the bucket's window ends after the data horizon.
    pub complete: bool,
}

/// Another change in the analysis span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfounderInput {
    /// The other annotation.
    pub annotation_id: Uuid,
    /// Its kind.
    pub kind: AnnotationKind,
    /// Its label (the restricted label when restricted).
    pub label: String,
    /// Its ref.
    pub reference: Option<String>,
    /// Whether the caller may not see its source.
    pub restricted: bool,
}

/// Shares of one dimension's values in the pre and post windows (fractions, 0 to 1).
#[derive(Debug, Clone, PartialEq)]
pub struct MixInput {
    /// The dimension (`channel`, `country`, `account.plan`).
    pub dimension: String,
    /// Value to share before the change.
    pub pre_shares: BTreeMap<String, f64>,
    /// Value to share after the change.
    pub post_shares: BTreeMap<String, f64>,
}

/// Everything the estimator needs.
#[derive(Debug, Clone, PartialEq)]
pub struct EstimateInput {
    /// The annotation.
    pub annotation_id: Uuid,
    /// The metric key.
    pub metric_key: String,
    /// The certified version used.
    pub metric_version: u32,
    /// When the change took effect.
    pub change_at: Timestamp,
    /// Pooled or level.
    pub kind: MetricKind,
    /// Day or week buckets.
    pub grain: Grain,
    /// Set for cohort metrics (`conversion`, `retention`).
    pub cohort: Option<CohortWindow>,
    /// The fetched buckets, in any order.
    pub buckets: Vec<Bucket>,
    /// How far the data is complete.
    pub data_through: Timestamp,
    /// When the readout is computed (stored, not used in the maths).
    pub computed_at: Timestamp,
    /// Other changes in the analysis span.
    pub confounders: Vec<ConfounderInput>,
    /// Traffic-mix shares per checked dimension.
    pub mix: Vec<MixInput>,
    /// Whether an `experiment` annotation shares this annotation's ref.
    pub has_experiment_on_same_ref: bool,
    /// The bootstrap seed (derived from the inputs hash).
    pub seed: u64,
}

/// A bucket that counts.
#[derive(Debug, Clone, Copy)]
struct Used {
    start: i64,
    num: f64,
    den: f64,
    val: f64,
}

pub(crate) fn secs(t: Timestamp) -> i64 {
    t.as_jiff().as_second()
}

pub(crate) fn ts(s: i64) -> Timestamp {
    jiff::Timestamp::from_second(s).map_or_else(
        |_| Timestamp::from_jiff(jiff::Timestamp::UNIX_EPOCH),
        Timestamp::from_jiff,
    )
}

pub(crate) fn bucket_len(grain: Grain) -> i64 {
    match grain {
        Grain::Day => DAY,
        Grain::Week => WEEK,
    }
}

/// The start of the bucket containing `t`.
pub(crate) fn bucket_start(t: i64, grain: Grain) -> i64 {
    let day = t.div_euclid(DAY);
    match grain {
        Grain::Day => day * DAY,
        // 1970-01-01 was a Thursday, so day 0 is 3 days after a Monday.
        Grain::Week => (day - (day + 3).rem_euclid(7)) * DAY,
    }
}

fn lag(cohort: Option<CohortWindow>) -> i64 {
    cohort.map_or(0, |c| {
        (i64::from(c.offset_days) + i64::from(c.length_days)) * DAY
    })
}

/// The windows of a readout, in epoch seconds (what [`estimate`] uses and the service fetches).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Span {
    /// The first instant the estimate reads (the start of the trend span).
    pub fetch_from: i64,
    pub pre_start: i64,
    pub pre_end: i64,
    pub post_start: i64,
    pub post_end: i64,
}

/// The windows around a change.
pub(crate) fn span(change_at: Timestamp, grain: Grain, cohort: Option<CohortWindow>) -> Span {
    let change_start = bucket_start(secs(change_at), grain);
    let post_start = change_start + bucket_len(grain);
    let pre_end = change_start - lag(cohort);
    Span {
        fetch_from: pre_end - TREND_SPAN,
        pre_start: pre_end - WINDOW,
        pre_end,
        post_start,
        post_end: post_start + WINDOW,
    }
}

/// The instant the last post bucket is closed: the end of the post window plus a cohort lag.
fn post_closure(input: &EstimateInput) -> i64 {
    let change = secs(input.change_at);
    let change_end = bucket_start(change, input.grain) + bucket_len(input.grain);
    change_end + WINDOW + lag(input.cohort)
}

/// When a readout freezes: seven days after the last post bucket is closed.
#[must_use]
pub fn final_after(input: &EstimateInput) -> Timestamp {
    ts(post_closure(input) + FINAL_GRACE)
}

/// The one freeze rule: a readout is final (and never recomputed) once it was computed at or
/// after `final_at` AND its data reached the last post bucket's closure (`final_at` minus the
/// grace). A stalled ingestion watermark therefore keeps a partial estimate open.
#[must_use]
pub fn is_frozen(
    computed_at: Option<Timestamp>,
    data_through: Option<Timestamp>,
    final_at: Option<Timestamp>,
) -> bool {
    match (computed_at, data_through, final_at) {
        (Some(computed), Some(through), Some(final_at)) => {
            secs(computed) >= secs(final_at) && secs(through) >= secs(final_at) - FINAL_GRACE
        }
        _ => false,
    }
}

fn usable(kind: MetricKind, b: &Bucket) -> bool {
    if !b.complete {
        return false;
    }
    match kind {
        MetricKind::Pooled => {
            b.numerator.is_finite() && b.denominator.is_finite() && b.denominator > 0.0
        }
        MetricKind::Level => b.value.is_finite(),
    }
}

fn to_used(b: &Bucket) -> Used {
    Used {
        start: secs(b.start),
        num: b.numerator,
        den: b.denominator,
        val: b.value,
    }
}

/// The metric over a set of buckets; `None` when empty or the denominator is zero.
fn metric(kind: MetricKind, buckets: &[&Used]) -> Option<f64> {
    if buckets.is_empty() {
        return None;
    }
    match kind {
        MetricKind::Pooled => {
            let (n, d) = buckets
                .iter()
                .fold((0.0, 0.0), |(n, d), b| (n + b.num, d + b.den));
            (d > 0.0).then(|| n / d)
        }
        MetricKind::Level => {
            #[allow(clippy::cast_precision_loss, reason = "bucket counts are tiny")]
            let len = buckets.len() as f64;
            Some(buckets.iter().map(|b| b.val).sum::<f64>() / len)
        }
    }
}

fn denominator(buckets: &[&Used]) -> f64 {
    buckets.iter().map(|b| b.den).sum()
}

/// Weekly aggregates of `[from, from + weeks * 7 days)`; a week with no usable bucket is `None`.
/// With `full`, a week counts only when every bucket of it is present.
fn week_values(
    kind: MetricKind,
    grain: Grain,
    buckets: &[&Used],
    from: i64,
    weeks: i64,
    full: bool,
) -> Vec<Option<f64>> {
    let per_week = usize::try_from(WEEK / bucket_len(grain)).unwrap_or(7);
    (0..weeks)
        .map(|w| {
            let lo = from + w * WEEK;
            let in_week: Vec<&Used> = buckets
                .iter()
                .copied()
                .filter(|b| b.start >= lo && b.start < lo + WEEK)
                .collect();
            if full && in_week.len() < per_week {
                None
            } else {
                metric(kind, &in_week)
            }
        })
        .collect()
}

fn median(mut values: Vec<f64>) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(f64::total_cmp);
    let mid = values.len() / 2;
    Some(if values.len() % 2 == 1 {
        values[mid]
    } else {
        f64::midpoint(values[mid - 1], values[mid])
    })
}

/// Ordinary least squares `y = a + b x`; `None` for fewer than two distinct x.
fn ols(points: &[(f64, f64)]) -> Option<(f64, f64)> {
    #[allow(clippy::cast_precision_loss, reason = "a handful of points")]
    let n = points.len() as f64;
    if points.len() < 2 {
        return None;
    }
    let mx = points.iter().map(|p| p.0).sum::<f64>() / n;
    let my = points.iter().map(|p| p.1).sum::<f64>() / n;
    let sxx: f64 = points.iter().map(|p| (p.0 - mx).powi(2)).sum();
    if sxx <= 0.0 {
        return None;
    }
    let sxy: f64 = points.iter().map(|p| (p.0 - mx) * (p.1 - my)).sum();
    let slope = sxy / sxx;
    Some((my - slope * mx, slope))
}

/// Strata of bucket indices: weekday strata for plain daily buckets, one stratum otherwise.
fn strata(grain: Grain, cohort: bool, buckets: &[&Used]) -> Vec<Vec<usize>> {
    if grain == Grain::Day && !cohort {
        let mut by_day: BTreeMap<i64, Vec<usize>> = BTreeMap::new();
        for (i, b) in buckets.iter().enumerate() {
            by_day
                .entry((b.start.div_euclid(DAY) + 3).rem_euclid(7))
                .or_default()
                .push(i);
        }
        by_day.into_values().collect()
    } else {
        vec![(0..buckets.len()).collect()]
    }
}

fn resampled_metric(
    kind: MetricKind,
    buckets: &[&Used],
    strata: &[Vec<usize>],
    rng: &mut StdRng,
) -> Option<f64> {
    let mut picked: Vec<&Used> = Vec::with_capacity(buckets.len());
    for stratum in strata {
        for _ in 0..stratum.len() {
            let i = stratum[rng.gen_range(0..stratum.len())];
            picked.push(buckets[i]);
        }
    }
    metric(kind, &picked)
}

/// Linear-interpolated percentile of sorted values, `p` in 0 to 1.
fn percentile(sorted: &[f64], p: f64) -> f64 {
    #[allow(clippy::cast_precision_loss, reason = "2,000 values")]
    let pos = p * (sorted.len() - 1) as f64;
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "0 <= pos < len"
    )]
    let lo = pos.floor() as usize;
    let hi = (lo + 1).min(sorted.len() - 1);
    #[allow(clippy::cast_precision_loss, reason = "2,000 values")]
    let frac = pos - lo as f64;
    sorted[lo] + (sorted[hi] - sorted[lo]) * frac
}

fn mix_shift(m: &MixInput) -> bool {
    let mut keys: Vec<&String> = m.pre_shares.keys().chain(m.post_shares.keys()).collect();
    keys.sort();
    keys.dedup();
    keys.into_iter().any(|k| {
        let pre = m.pre_shares.get(k).copied().unwrap_or(0.0);
        let post = m.post_shares.get(k).copied().unwrap_or(0.0);
        (post - pre).abs() > MIX_SHIFT + 1e-9
    })
}

/// Computes the readout.
#[must_use]
pub fn estimate(input: &EstimateInput) -> ImpactReadout {
    let kind = input.kind;
    let grain = input.grain;
    let lag = lag(input.cohort);
    let change_start = bucket_start(secs(input.change_at), grain);
    let change_end = change_start + bucket_len(grain);
    let data_through = secs(input.data_through);

    // Pre: the 28 days of buckets closed by the change bucket's start (a cohort bucket also needs
    // its measured window to have ended). Post: buckets from the change bucket's end, closed by
    // `data_through`.
    let pre_end = change_start - lag;
    let pre_start = pre_end - WINDOW;
    let post_start = change_end;
    let post_end = post_start + WINDOW;
    let len = bucket_len(grain);

    let used: Vec<Used> = input
        .buckets
        .iter()
        .filter(|b| usable(kind, b))
        .map(to_used)
        .collect();
    let mut seen = std::collections::BTreeSet::new();
    let pre: Vec<&Used> = used
        .iter()
        .filter(|b| b.start >= pre_start && b.start + len <= pre_end && seen.insert(b.start))
        .collect();
    seen.clear();
    let post: Vec<&Used> = used
        .iter()
        .filter(|b| {
            b.start >= post_start
                && b.start + len <= post_end
                && b.start + len + lag <= data_through
                && seen.insert(b.start)
        })
        .collect();

    let confounders: Vec<Confounder> = input
        .confounders
        .iter()
        .map(|c| Confounder {
            annotation_id: c.annotation_id,
            kind: c.kind,
            label: c.label.clone(),
            reference: c.reference.clone(),
            restricted: c.restricted,
        })
        .collect();
    let confounded = input
        .confounders
        .iter()
        .any(|c| c.kind != AnnotationKind::Experiment);
    let mut flags: Vec<String> = Vec::new();
    if confounded {
        flags.push("confounded".to_owned());
    }
    for m in &input.mix {
        if mix_shift(m) {
            flags.push(format!("traffic_mix_changed:{}", m.dimension));
        }
    }
    let checked_dimensions: Vec<String> = input.mix.iter().map(|m| m.dimension.clone()).collect();

    let (min_pre, min_post) = match grain {
        Grain::Day => (MIN_PRE_DAYS, MIN_POST_DAYS),
        Grain::Week => (MIN_PRE_WEEKS, MIN_POST_WEEKS),
    };
    let enough = pre.len() >= min_pre
        && post.len() >= min_post
        && (kind == MetricKind::Level
            || (denominator(&pre) >= MIN_DENOMINATOR && denominator(&post) >= MIN_DENOMINATOR));
    let final_at = Some(final_after(input));

    let base = ImpactReadout {
        annotation_id: input.annotation_id,
        metric_key: input.metric_key.clone(),
        metric_version: input.metric_version,
        method: METHOD.to_owned(),
        status: ImpactStatus::InsufficientData,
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
        confounders,
        flags,
        checked_dimensions,
        data_through: Some(input.data_through),
        computed_at: Some(input.computed_at),
        final_at,
    };
    let (Some(pre_value), Some(post_value)) = (metric(kind, &pre), metric(kind, &post)) else {
        return base;
    };
    if !enough {
        return base;
    }
    let delta = post_value - pre_value;

    // Trend-adjusted: eight full pre weeks, a line through their weekly values, projected over
    // the post weeks.
    let trend_from = pre_end - TREND_SPAN;
    let trend_pool: Vec<&Used> = used
        .iter()
        .filter(|b| b.start >= trend_from && b.start + len <= pre_end)
        .collect();
    let pre_weeks = week_values(kind, grain, &trend_pool, trend_from, 8, true);
    #[allow(clippy::cast_precision_loss, reason = "week indexes are tiny")]
    let trend_estimate: Option<f64> = if pre_weeks.iter().all(Option::is_some) {
        let line: Vec<(f64, f64)> = pre_weeks
            .iter()
            .enumerate()
            .filter_map(|(i, v)| v.map(|v| (i as f64, v)))
            .collect();
        let post_weeks = week_values(kind, grain, &post, post_start, 4, false);
        ols(&line).and_then(|(a, b)| {
            let diffs: Vec<f64> = post_weeks
                .iter()
                .enumerate()
                .filter_map(|(k, v)| {
                    v.map(|v| {
                        let x = (post_start + k as i64 * WEEK - trend_from) as f64 / WEEK as f64;
                        v - (a + b * x)
                    })
                })
                .collect();
            (!diffs.is_empty()).then(|| diffs.iter().sum::<f64>() / diffs.len() as f64)
        })
    } else {
        None
    };
    let trend_disagrees = trend_estimate.is_some_and(|t| {
        t.abs() > SIGN_EPS && delta.abs() > SIGN_EPS && (t > 0.0) != (delta > 0.0)
    });

    // Interval: stratified bootstrap.
    let cohort = input.cohort.is_some();
    let pre_strata = strata(grain, cohort, &pre);
    let post_strata = strata(grain, cohort, &post);
    let mut rng = StdRng::seed_from_u64(input.seed);
    let mut deltas: Vec<f64> = Vec::with_capacity(RESAMPLES);
    for _ in 0..RESAMPLES {
        let p = resampled_metric(kind, &pre, &pre_strata, &mut rng);
        let q = resampled_metric(kind, &post, &post_strata, &mut rng);
        if let (Some(p), Some(q)) = (p, q) {
            deltas.push(q - p);
        }
    }
    deltas.sort_by(f64::total_cmp);
    let (ci_low, ci_high) = if deltas.is_empty() {
        (delta, delta)
    } else {
        (percentile(&deltas, 0.025), percentile(&deltas, 0.975))
    };
    let no_clear_change = ci_low <= 0.0 && 0.0 <= ci_high;

    // Hint: the change beats the typical week-to-week variation of the pre weeks.
    let hint_weeks: Vec<f64> = if pre_weeks.iter().all(Option::is_some) {
        pre_weeks.iter().flatten().copied().collect()
    } else {
        week_values(kind, grain, &pre, pre_end - WINDOW, 4, true)
            .into_iter()
            .flatten()
            .collect()
    };
    let wow: Vec<f64> = hint_weeks.windows(2).map(|w| (w[1] - w[0]).abs()).collect();
    let worth_ab = !input.has_experiment_on_same_ref
        && median(wow).is_some_and(|typical| delta.abs() > typical);

    let mut out = base;
    if trend_disagrees {
        out.flags.push("trend_disagrees".to_owned());
    }
    if worth_ab {
        out.flags.push("worth_ab_test".to_owned());
    }
    out.status = if confounded {
        ImpactStatus::Confounded
    } else if is_frozen(
        Some(input.computed_at),
        Some(input.data_through),
        Some(final_after(input)),
    ) {
        ImpactStatus::Final
    } else {
        ImpactStatus::Provisional
    };
    out.estimate = Some(delta);
    out.ci_low = Some(ci_low);
    out.ci_high = Some(ci_high);
    out.trend_estimate = trend_estimate;
    out.trend_disagrees = trend_disagrees;
    out.no_clear_change = no_clear_change;
    out.n_pre = u32::try_from(pre.len()).ok();
    out.n_post = u32::try_from(post.len()).ok();
    out.pre = Some(ImpactWindow {
        from: ts(pre_start),
        to: ts(pre_end),
        value: pre_value,
    });
    out.post = Some(ImpactWindow {
        from: ts(post_start),
        to: ts(post_end),
        value: post_value,
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHANGE: &str = "2026-06-10T12:00:00Z"; // a Wednesday
    const FIRST: &str = "2026-03-02T00:00:00Z"; // a Monday

    fn t(s: &str) -> Timestamp {
        s.parse().expect("timestamp")
    }

    fn day_bucket(day: i64, num: f64, den: f64, val: f64) -> Bucket {
        Bucket {
            start: ts(secs(t(FIRST)) + day * DAY),
            numerator: num,
            denominator: den,
            value: val,
            complete: true,
        }
    }

    fn day_of(s: &str) -> i64 {
        (secs(t(s)) - secs(t(FIRST))) / DAY
    }

    /// Daily rate series: `rate(day)` with 1,000 units a day, from FIRST for `days` days.
    fn rate_series(days: i64, rate: impl Fn(i64) -> f64) -> Vec<Bucket> {
        (0..days)
            .map(|d| {
                let r = rate(d);
                day_bucket(d, (r * 1000.0).round(), 1000.0, r)
            })
            .collect()
    }

    fn input(buckets: Vec<Bucket>) -> EstimateInput {
        EstimateInput {
            annotation_id: Uuid::nil(),
            metric_key: "MET-1".to_owned(),
            metric_version: 1,
            change_at: t(CHANGE),
            kind: MetricKind::Pooled,
            grain: Grain::Day,
            cohort: None,
            buckets,
            data_through: t("2026-08-01T00:00:00Z"),
            computed_at: t("2026-08-01T01:00:00Z"),
            confounders: vec![],
            mix: vec![],
            has_experiment_on_same_ref: false,
            seed: 42,
        }
    }

    fn noisy(seed: u64, amp: f64) -> impl Fn(i64) -> f64 {
        let mut rng = StdRng::seed_from_u64(seed);
        let noise: Vec<f64> = (0..400).map(|_| rng.gen_range(-amp..amp)).collect();
        let weekday = [0.0, 0.002, -0.002, 0.001, -0.001, 0.003, -0.003];
        move |d| {
            let wd = usize::try_from(d.rem_euclid(7)).expect("weekday");
            noise[usize::try_from(d).expect("day")] + weekday[wd]
        }
    }

    fn confounder(kind: AnnotationKind) -> ConfounderInput {
        ConfounderInput {
            annotation_id: Uuid::nil(),
            kind,
            label: "Other change".to_owned(),
            reference: Some("T-9".to_owned()),
            restricted: false,
        }
    }

    #[test]
    fn step_change_of_four_points_is_found() {
        let change_day = day_of(CHANGE);
        let f = noisy(3, 0.02);
        let r = estimate(&input(rate_series(160, |d| {
            0.25 + f(d) + if d > change_day { 0.04 } else { 0.0 }
        })));
        let est = r.estimate.expect("numbers");
        assert!((est - 0.04).abs() < 0.006, "delta {est}");
        let (lo, hi) = (r.ci_low.expect("lo"), r.ci_high.expect("hi"));
        assert!(lo < 0.04 && 0.04 < hi, "interval {lo}..{hi}");
        assert!(lo > 0.0, "interval must exclude 0: {lo}");
        assert!(!r.no_clear_change);
        assert_eq!(r.method, "pre/post (observational)");
        assert_eq!((r.n_pre, r.n_post), (Some(28), Some(28)));
        assert_eq!(r.status, ImpactStatus::Final);
        // 8 pre weeks exist and the series is flat before the change: the trend agrees.
        assert!(!r.trend_disagrees);
        assert!(r.trend_estimate.expect("trend") > 0.03);
    }

    #[test]
    fn linear_trend_without_change_is_explained_by_the_trend() {
        let r = estimate(&input(rate_series(160, |d| 0.20 + 0.001 * d as f64)));
        let est = r.estimate.expect("numbers");
        assert!(est > 0.025, "plain delta {est}");
        let trend = r.trend_estimate.expect("trend");
        assert!(trend.abs() < 1e-3, "trend delta {trend}");
    }

    #[test]
    fn trend_disagreeing_in_sign_is_flagged() {
        let change_day = day_of(CHANGE);
        // Rising 0.1 pp a day, with a 1 pp drop at the change: plain +1.9 pp, trend about -1 pp.
        let r = estimate(&input(rate_series(160, |d| {
            0.20 + 0.001 * d as f64 - if d > change_day { 0.01 } else { 0.0 }
        })));
        assert!(r.estimate.expect("plain") > 0.01);
        assert!(r.trend_estimate.expect("trend") < -0.005);
        assert!(r.trend_disagrees);
        assert!(r.flags.contains(&"trend_disagrees".to_owned()));
    }

    #[test]
    fn weekday_pattern_without_change_has_no_clear_change() {
        let wd = [0.0, 0.01, -0.01, 0.02, -0.02, 0.03, -0.03];
        let r = estimate(&input(rate_series(160, |d| {
            0.25 + wd[usize::try_from(d.rem_euclid(7)).expect("wd")]
        })));
        assert!(r.estimate.expect("est").abs() < 1e-9);
        assert!(r.ci_low.expect("lo") <= 0.0 && r.ci_high.expect("hi") >= 0.0);
        assert!(r.no_clear_change);
        assert!(!r.flags.iter().any(|f| f == "worth_ab_test"));
    }

    #[test]
    fn concurrent_release_confounds_but_an_experiment_is_only_listed() {
        let mut i = input(rate_series(160, noisy(3, 0.005)));
        i.confounders = vec![confounder(AnnotationKind::Experiment)];
        let r = estimate(&i);
        assert_eq!(r.status, ImpactStatus::Final);
        assert_eq!(r.confounders.len(), 1);
        assert!(!r.flags.contains(&"confounded".to_owned()));

        i.confounders.push(confounder(AnnotationKind::Release));
        let r = estimate(&i);
        assert_eq!(r.status, ImpactStatus::Confounded);
        assert!(r.flags.contains(&"confounded".to_owned()));
        assert_eq!(r.confounders.len(), 2);
        assert!(r.estimate.is_some(), "numbers still shown");
    }

    #[test]
    fn cohort_metric_counts_only_closed_buckets_and_stays_provisional() {
        // Window starts 1 day after the anchor and lasts 7 days: a bucket is closed 8 days after
        // its end.
        let mut i = input(vec![]);
        i.cohort = Some(CohortWindow {
            offset_days: 1,
            length_days: 7,
        });
        i.data_through = t("2026-07-05T00:00:00Z");
        i.computed_at = t("2026-07-05T01:00:00Z");
        let last_closed = day_of("2026-06-26T00:00:00Z"); // end Jun 27 + 8 days = Jul 5
        let pre_last = day_of("2026-06-01T00:00:00Z"); // end Jun 2 + 8 days = Jun 10 (bound)
        i.buckets = rate_series(160, |d| {
            if d <= pre_last || (day_of("2026-06-11T00:00:00Z")..=last_closed).contains(&d) {
                if d > pre_last { 0.30 } else { 0.20 }
            } else {
                0.90 // not closed, or the change bucket and the days before the bound
            }
        });
        let r = estimate(&i);
        assert_eq!(r.n_pre, Some(28), "28 closed pre buckets");
        assert_eq!(r.n_post, Some(16), "Jun 11 to Jun 26");
        assert!((r.pre.expect("pre").value - 0.20).abs() < 1e-9);
        assert!((r.post.expect("post").value - 0.30).abs() < 1e-9);
        assert_eq!(r.status, ImpactStatus::Provisional);
        // 28 post days end Jul 9; closed 8 days later; frozen 7 days after that.
        assert_eq!(final_after(&i), t("2026-07-24T00:00:00Z"));
    }

    #[test]
    fn a_stalled_watermark_keeps_the_estimate_provisional() {
        // Post window ends Jul 9, frozen from Jul 16; the data stops on Jul 5, before the
        // closure, so computing after Jul 16 does not make it final.
        let mut i = input(rate_series(160, |_| 0.25));
        i.computed_at = t("2026-07-20T00:00:00Z");
        i.data_through = t("2026-07-05T00:00:00Z");
        assert_eq!(estimate(&i).status, ImpactStatus::Provisional);
        assert!(!is_frozen(
            Some(i.computed_at),
            Some(i.data_through),
            Some(final_after(&i))
        ));
        // Data through the closure (Jul 9) completes it.
        i.data_through = t("2026-07-09T00:00:00Z");
        assert_eq!(estimate(&i).status, ImpactStatus::Final);
        assert!(is_frozen(
            Some(i.computed_at),
            Some(i.data_through),
            Some(final_after(&i))
        ));
    }

    #[test]
    fn final_only_once_frozen() {
        // Post window ends Jul 9; frozen from Jul 16 (7 days later).
        let mut i = input(rate_series(160, |_| 0.25));
        i.data_through = t("2026-08-01T00:00:00Z");
        i.computed_at = t("2026-07-15T23:59:59Z");
        assert_eq!(final_after(&i), t("2026-07-16T00:00:00Z"));
        assert_eq!(estimate(&i).status, ImpactStatus::Provisional);
        i.computed_at = t("2026-07-16T00:00:00Z");
        assert_eq!(estimate(&i).status, ImpactStatus::Final);
        // Precedence: confounded still wins over final.
        i.confounders = vec![confounder(AnnotationKind::Release)];
        assert_eq!(estimate(&i).status, ImpactStatus::Confounded);
    }

    #[test]
    fn change_bucket_is_dropped_for_days_and_for_weeks() {
        let change_day = day_of(CHANGE);
        let mut daily = rate_series(160, |_| 0.25);
        daily[usize::try_from(change_day).expect("i")].numerator = 900.0; // garbage
        let r = estimate(&input(daily));
        assert_eq!((r.n_pre, r.n_post), (Some(28), Some(28)));
        assert!((r.estimate.expect("est")).abs() < 1e-9);
        assert_eq!(r.pre.expect("pre").to, t("2026-06-10T00:00:00Z"));
        assert_eq!(r.post.expect("post").from, t("2026-06-11T00:00:00Z"));

        // Weekly: the change week is Jun 8 to Jun 15; garbage in it must not count.
        let weeks: Vec<Bucket> = (0..22)
            .map(|w| {
                let start = ts(secs(t(FIRST)) + w * WEEK);
                let in_change_week = start == t("2026-06-08T00:00:00Z");
                Bucket {
                    start,
                    numerator: if in_change_week { 9000.0 } else { 2500.0 },
                    denominator: 10_000.0,
                    value: 0.25,
                    complete: true,
                }
            })
            .collect();
        let mut i = input(weeks);
        i.grain = Grain::Week;
        let r = estimate(&i);
        assert_eq!((r.n_pre, r.n_post), (Some(4), Some(4)));
        assert!(r.estimate.expect("est").abs() < 1e-9);
        assert_eq!(r.pre.expect("pre").to, t("2026-06-08T00:00:00Z"));
        assert_eq!(r.post.expect("post").from, t("2026-06-15T00:00:00Z"));
    }

    #[test]
    fn incomplete_points_are_ignored() {
        let mut buckets = rate_series(160, |_| 0.25);
        let first_post = usize::try_from(day_of("2026-06-11T00:00:00Z")).expect("i");
        for b in &mut buckets[first_post..first_post + 5] {
            b.complete = false;
            b.numerator = 999.0;
        }
        let r = estimate(&input(buckets));
        assert_eq!(r.n_post, Some(23));
        assert!(r.estimate.expect("est").abs() < 1e-9);
    }

    #[test]
    fn too_little_data_gives_no_numbers() {
        let keep = |from: &str, to: &str, buckets: Vec<Bucket>| -> Vec<Bucket> {
            let (a, b) = (day_of(from), day_of(to));
            buckets
                .into_iter()
                .enumerate()
                .filter(|(i, _)| {
                    let d = i64::try_from(*i).expect("i");
                    d < a || d >= b
                })
                .map(|(_, x)| x)
                .collect()
        };
        // 20 pre days: drop the 8 oldest of the 28.
        let r = estimate(&input(keep(
            "2026-05-13T00:00:00Z",
            "2026-05-21T00:00:00Z",
            rate_series(160, |_| 0.25),
        )));
        assert_eq!(r.status, ImpactStatus::InsufficientData);
        assert!(r.estimate.is_none() && r.ci_low.is_none() && r.pre.is_none() && r.n_pre.is_none());
        // 21 pre days is enough.
        let r = estimate(&input(keep(
            "2026-05-13T00:00:00Z",
            "2026-05-20T00:00:00Z",
            rate_series(160, |_| 0.25),
        )));
        assert_eq!(r.n_pre, Some(21));
        assert_ne!(r.status, ImpactStatus::InsufficientData);
        // 13 post days: the data ends on Jun 24; 14 (Jun 25) is enough.
        let mut i = input(rate_series(160, |_| 0.25));
        i.data_through = t("2026-06-24T00:00:00Z");
        assert_eq!(estimate(&i).status, ImpactStatus::InsufficientData);
        i.data_through = t("2026-06-25T00:00:00Z");
        assert_eq!(estimate(&i).n_post, Some(14));
        // Denominators: 199 units in the pre window, then 200.
        let mut b = rate_series(160, |_| 0.25);
        let pre_first = usize::try_from(day_of("2026-05-13T00:00:00Z")).expect("i");
        for (k, x) in b[pre_first..pre_first + 28].iter_mut().enumerate() {
            x.denominator = if k == 0 { 10.0 } else { 7.0 };
            x.numerator = 1.0;
        }
        let r = estimate(&input(b.clone()));
        assert_eq!(
            r.status,
            ImpactStatus::InsufficientData,
            "10 + 27 * 7 = 199"
        );
        b[pre_first].denominator = 11.0;
        assert_ne!(estimate(&input(b)).status, ImpactStatus::InsufficientData);
    }

    #[test]
    fn weekly_metric_uses_weekly_buckets() {
        // Mar 2 + 14 weeks = Jun 8, the change week; it holds garbage.
        let weeks: Vec<Bucket> = (0..22)
            .map(|w| Bucket {
                start: ts(secs(t(FIRST)) + w * WEEK),
                numerator: 0.0,
                denominator: 0.0,
                value: match w {
                    14 => 999.0,
                    ..=13 => 100.0,
                    _ => 120.0,
                },
                complete: true,
            })
            .collect();
        let mut i = input(weeks);
        i.kind = MetricKind::Level;
        i.grain = Grain::Week;
        let r = estimate(&i);
        assert_eq!((r.n_pre, r.n_post), (Some(4), Some(4)));
        assert!((r.estimate.expect("est") - 20.0).abs() < 1e-9);
        // Two post weeks are enough, one is not.
        i.data_through = t("2026-06-29T00:00:00Z");
        assert_eq!(estimate(&i).n_post, Some(2));
        i.data_through = t("2026-06-22T00:00:00Z");
        assert_eq!(estimate(&i).status, ImpactStatus::InsufficientData);
    }

    #[test]
    fn identical_inputs_give_identical_intervals() {
        let f = noisy(11, 0.01);
        let i = input(rate_series(160, |d| 0.25 + f(d)));
        assert_eq!(estimate(&i), estimate(&i));
        let mut j = i.clone();
        j.seed = 43;
        assert_ne!(estimate(&i).ci_low, estimate(&j).ci_low);
    }

    #[test]
    fn mix_flags_six_points_and_not_four() {
        let shares = |a: f64| -> BTreeMap<String, f64> {
            BTreeMap::from([("paid".to_owned(), a), ("organic".to_owned(), 1.0 - a)])
        };
        let mut i = input(rate_series(160, |_| 0.25));
        i.mix = vec![
            MixInput {
                dimension: "channel".to_owned(),
                pre_shares: shares(0.30),
                post_shares: shares(0.36),
            },
            MixInput {
                dimension: "country".to_owned(),
                pre_shares: shares(0.30),
                post_shares: shares(0.34),
            },
        ];
        let r = estimate(&i);
        assert!(r.flags.contains(&"traffic_mix_changed:channel".to_owned()));
        assert!(!r.flags.contains(&"traffic_mix_changed:country".to_owned()));
        assert_eq!(r.checked_dimensions, vec!["channel", "country"]);
    }

    #[test]
    fn hint_needs_a_change_above_typical_week_to_week_variation() {
        // Pre weeks 100, 102, 101, 103: week-to-week changes 2, 1, 2 (median 2).
        let first = day_of("2026-05-13T00:00:00Z");
        let level = |post: f64| -> Vec<Bucket> {
            (first..160)
                .map(|d| {
                    let value = if d < day_of(CHANGE) {
                        [100.0, 102.0, 101.0, 103.0][usize::try_from((d - first) / 7).expect("w")]
                    } else {
                        post
                    };
                    day_bucket(d, 0.0, 0.0, value)
                })
                .collect()
        };
        let mut i = input(level(110.0));
        i.kind = MetricKind::Level;
        let hinted = |r: &ImpactReadout| r.flags.contains(&"worth_ab_test".to_owned());
        let r = estimate(&i);
        assert!((r.estimate.expect("est") - 8.5).abs() < 1e-9);
        assert!(hinted(&r));
        // |delta| = 1 is below the median change of 2.
        let mut small = input(level(102.5));
        small.kind = MetricKind::Level;
        assert!(!hinted(&estimate(&small)));
        // An experiment on the same ref suppresses the hint.
        i.has_experiment_on_same_ref = true;
        assert!(!hinted(&estimate(&i)));
    }
}
