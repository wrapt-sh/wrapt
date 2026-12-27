//! `compare`: treatment against control from sufficient statistics (ADR-0072 §1–§3).
//!
//! Every formula mirrors GrowthBook's `gbstats` at the pinned commit (see
//! `golden/generate.py`): unbiased moments, pooled CUPED θ, the delta method for ratio metrics
//! (with and without regression adjustment), Welch–Satterthwaite degrees of freedom.

use crate::dist;
use crate::moments::{bilinear, cov, mean, var};
use crate::sequential;
use crate::types::{
    AnalysisConfig, AnalysisMode, Arm, ArmStats, ArmSummary, Comparison, Effect, Estimate,
    InputError, InsufficientReason, MetricKind, NotComparable, NotEstimableReason,
};

/// Below this magnitude a ratio-CUPED θ is treated as zero (gbstats).
const RATIO_THETA_EPS: f64 = 1e-8;

#[allow(clippy::cast_precision_loss)]
fn fl(n: u64) -> f64 {
    n as f64
}

fn invalid(e: InputError) -> NotComparable {
    NotComparable::InvalidInput(e)
}

// ---------------------------------------------------------------- validation

fn arm_label(arm: Arm) -> &'static str {
    match arm {
        Arm::Control => "control",
        Arm::Treatment => "treatment",
    }
}

fn check_finite(arm: Arm, name: &str, v: f64) -> Result<(), NotComparable> {
    if v.is_finite() {
        Ok(())
    } else {
        Err(invalid(InputError::NonFiniteInput {
            field: format!("{}.{name}", arm_label(arm)),
        }))
    }
}

fn check_non_negative(arm: Arm, name: &str, v: f64) -> Result<(), NotComparable> {
    if v < 0.0 {
        Err(invalid(InputError::NegativeSumOfSquares {
            field: format!("{}.{name}", arm_label(arm)),
        }))
    } else {
        Ok(())
    }
}

fn validate_config(cfg: &AnalysisConfig) -> Result<(), NotComparable> {
    if !(cfg.alpha > 0.0 && cfg.alpha < 1.0) {
        return Err(invalid(InputError::AlphaOutOfRange));
    }
    if let AnalysisMode::Sequential { n_star: 0 } = cfg.mode {
        return Err(invalid(InputError::NStarZero));
    }
    if cfg.min_units < 2 {
        return Err(invalid(InputError::MinUnitsTooSmall));
    }
    Ok(())
}

fn validate_arm(arm: Arm, a: &ArmStats, cfg: &AnalysisConfig) -> Result<(), NotComparable> {
    check_finite(arm, "sum", a.sum)?;
    check_finite(arm, "sum_sq", a.sum_sq)?;
    check_non_negative(arm, "sum_sq", a.sum_sq)?;
    if let Some(r) = &a.ratio {
        check_finite(arm, "ratio.den_sum", r.den_sum)?;
        check_finite(arm, "ratio.den_sum_sq", r.den_sum_sq)?;
        check_finite(arm, "ratio.num_den_sum", r.num_den_sum)?;
        check_non_negative(arm, "ratio.den_sum_sq", r.den_sum_sq)?;
    }
    if let Some(c) = &a.cov {
        check_finite(arm, "cov.sum", c.sum)?;
        check_finite(arm, "cov.sum_sq", c.sum_sq)?;
        check_finite(arm, "cov.sum_xy", c.sum_xy)?;
        check_non_negative(arm, "cov.sum_sq", c.sum_sq)?;
        if let Some(r) = &c.ratio {
            check_finite(arm, "cov.ratio.pre_den_sum", r.pre_den_sum)?;
            check_finite(arm, "cov.ratio.pre_den_sum_sq", r.pre_den_sum_sq)?;
            check_finite(arm, "cov.ratio.pre_num_pre_den_sum", r.pre_num_pre_den_sum)?;
            check_finite(arm, "cov.ratio.num_pre_den_sum", r.num_pre_den_sum)?;
            check_finite(arm, "cov.ratio.den_pre_num_sum", r.den_pre_num_sum)?;
            check_finite(arm, "cov.ratio.den_pre_den_sum", r.den_pre_den_sum)?;
            check_non_negative(arm, "cov.ratio.pre_den_sum_sq", r.pre_den_sum_sq)?;
        }
    }
    if cfg.metric == MetricKind::Conversion {
        if a.sum < 0.0 || a.sum > fl(a.n) {
            return Err(invalid(InputError::ConversionSumOutOfRange {
                field: format!("{}.sum", arm_label(arm)),
            }));
        }
        #[allow(clippy::float_cmp)]
        if a.sum_sq != a.sum {
            return Err(invalid(InputError::ConversionSumSqMismatch {
                field: format!("{}.sum_sq", arm_label(arm)),
            }));
        }
    }
    match (cfg.metric, a.ratio.is_some()) {
        (MetricKind::Ratio, false) => {
            return Err(invalid(InputError::RatioDataMissing { arm }));
        }
        (MetricKind::Conversion | MetricKind::Mean, true) => {
            return Err(invalid(InputError::RatioDataUnexpected { arm }));
        }
        _ => {}
    }
    Ok(())
}

fn validate_cuped(
    control: &ArmStats,
    treat: &ArmStats,
    cfg: &AnalysisConfig,
) -> Result<(), NotComparable> {
    if !cfg.cuped {
        return Ok(());
    }
    if control.cov.is_none() && treat.cov.is_none() {
        return Err(invalid(InputError::CupedWithoutCovariates));
    }
    for (arm, a) in [(Arm::Control, control), (Arm::Treatment, treat)] {
        match &a.cov {
            None => return Err(invalid(InputError::CupedDataMissing { arm })),
            Some(c) if cfg.metric == MetricKind::Ratio && c.ratio.is_none() => {
                return Err(invalid(InputError::CupedDataMissing { arm }));
            }
            Some(_) => {}
        }
    }
    Ok(())
}

fn check_thresholds(
    control: &ArmStats,
    treat: &ArmStats,
    cfg: &AnalysisConfig,
) -> Result<(), NotComparable> {
    for (arm, a) in [(Arm::Control, control), (Arm::Treatment, treat)] {
        if a.n < cfg.min_units {
            return Err(NotComparable::InsufficientData {
                arm,
                reason: InsufficientReason::TooFewUnits {
                    n: a.n,
                    min: cfg.min_units,
                },
            });
        }
        if cfg.metric == MetricKind::Conversion && a.sum < fl(cfg.min_conversions) {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let conversions = a.sum.round() as u64;
            return Err(NotComparable::InsufficientData {
                arm,
                reason: InsufficientReason::TooFewConversions {
                    conversions,
                    min: cfg.min_conversions,
                },
            });
        }
    }
    Ok(())
}

// ------------------------------------------------------------ arm statistics

/// One arm as analysed: the gbstats statistic plus what the relative scale needs.
#[derive(Debug, Clone, Copy, Default)]
struct ArmCalc {
    n: f64,
    /// Unadjusted mean (for a ratio, Σy/Σd).
    unadj: f64,
    /// The gbstats mean (CUPED-adjusted when θ applies).
    gb: f64,
    /// The analysed per-unit variance.
    var: f64,
    // CUPED mean and conversion: post and pre variance and their covariance.
    var_post: f64,
    var_pre: f64,
    cov_pp: f64,
    // Ratio CUPED: per-unit means, covariance matrix and ∇ at the pooled θ.
    beta: [f64; 4],
    lambda: [[f64; 4]; 4],
    grad: [f64; 4],
}

/// How the effects are analysed.
#[derive(Debug, Clone, Copy)]
enum Flavor {
    Plain,
    CupedMean { theta: f64 },
    CupedRatio { theta: f64 },
}

impl Flavor {
    fn theta(self) -> Option<f64> {
        match self {
            Flavor::Plain => None,
            Flavor::CupedMean { theta } | Flavor::CupedRatio { theta } => Some(theta),
        }
    }
}

struct Analysis {
    control: ArmCalc,
    treat: ArmCalc,
    flavor: Flavor,
    /// Pooled pre-period mean over both arms, when CUPED data is analysed.
    pooled_pre: Option<f64>,
}

/// Mean-like statistic (mean and conversion): per-arm sums.
struct MeanRaw {
    n: f64,
    sy: f64,
    syy: f64,
    sx: f64,
    sxx: f64,
    sxy: f64,
}

fn mean_raw(a: &ArmStats) -> MeanRaw {
    let (sx, sxx, sxy) = a
        .cov
        .map_or((0.0, 0.0, 0.0), |c| (c.sum, c.sum_sq, c.sum_xy));
    MeanRaw {
        n: fl(a.n),
        sy: a.sum,
        syy: a.sum_sq,
        sx,
        sxx,
        sxy,
    }
}

fn plain_mean_arm(r: &MeanRaw) -> ArmCalc {
    let m = mean(r.sy, r.n);
    let v = var(r.sy, r.syy, r.n);
    ArmCalc {
        n: r.n,
        unadj: m,
        gb: m,
        var: v,
        var_post: v,
        ..ArmCalc::default()
    }
}

fn cuped_mean_arm(r: &MeanRaw, theta: f64) -> ArmCalc {
    let ybar = mean(r.sy, r.n);
    let xbar = mean(r.sx, r.n);
    let var_post = var(r.sy, r.syy, r.n);
    let var_pre = var(r.sx, r.sxx, r.n);
    let cov_pp = cov(r.sy, r.sx, r.sxy, r.n);
    ArmCalc {
        n: r.n,
        unadj: ybar,
        gb: ybar - theta * xbar,
        var: var_post + theta * theta * var_pre - 2.0 * theta * cov_pp,
        var_post,
        var_pre,
        cov_pp,
        ..ArmCalc::default()
    }
}

fn analyse_mean(control: &ArmStats, treat: &ArmStats, cfg: &AnalysisConfig) -> Analysis {
    let (rc, rt) = (mean_raw(control), mean_raw(treat));
    if cfg.cuped {
        let n = rc.n + rt.n;
        let (sy, syy) = (rc.sy + rt.sy, rc.syy + rt.syy);
        let (sx, sxx, sxy) = (rc.sx + rt.sx, rc.sxx + rt.sxx, rc.sxy + rt.sxy);
        let var_x = var(sx, sxx, n);
        let var_y = var(sy, syy, n);
        let pooled_pre = Some(mean(sx, n));
        if var_x != 0.0 && var_y != 0.0 {
            let theta = cov(sy, sx, sxy, n) / var_x;
            return Analysis {
                control: cuped_mean_arm(&rc, theta),
                treat: cuped_mean_arm(&rt, theta),
                flavor: Flavor::CupedMean { theta },
                pooled_pre,
            };
        }
        return Analysis {
            control: plain_mean_arm(&rc),
            treat: plain_mean_arm(&rt),
            flavor: Flavor::Plain,
            pooled_pre,
        };
    }
    Analysis {
        control: plain_mean_arm(&rc),
        treat: plain_mean_arm(&rt),
        flavor: Flavor::Plain,
        pooled_pre: None,
    }
}

/// Per-unit means of (y, d) and their covariance block, for the plain ratio.
fn plain_ratio_arm(a: &ArmStats) -> ArmCalc {
    let n = fl(a.n);
    let r = a.ratio.unwrap_or(crate::types::RatioStats {
        den_sum: 0.0,
        den_sum_sq: 0.0,
        num_den_sum: 0.0,
    });
    let ratio = if r.den_sum == 0.0 {
        0.0
    } else {
        a.sum / r.den_sum
    };
    let (mu_m, mu_d) = (mean(a.sum, n), mean(r.den_sum, n));
    let var_m = var(a.sum, a.sum_sq, n);
    let var_d = var(r.den_sum, r.den_sum_sq, n);
    let cov_md = cov(a.sum, r.den_sum, r.num_den_sum, n);
    let v = if mu_d == 0.0 || n <= 1.0 {
        0.0
    } else {
        var_m / (mu_d * mu_d) - 2.0 * cov_md * mu_m / (mu_d * mu_d * mu_d)
            + mu_m * mu_m * var_d / (mu_d * mu_d * mu_d * mu_d)
    };
    ArmCalc {
        n,
        unadj: ratio,
        gb: ratio,
        var: v,
        ..ArmCalc::default()
    }
}

/// The 4-vector β, the 4×4 matrix Λ and the pre-period ratio sums of one arm for ratio CUPED.
struct RatioParts {
    beta: [f64; 4],
    lambda: [[f64; 4]; 4],
    /// Σz, the pre-period denominator sum.
    pre_den: f64,
    /// Σd, the denominator sum.
    den: f64,
}

fn ratio_cuped_parts(a: &ArmStats) -> Option<RatioParts> {
    let r = a.ratio?;
    let c = a.cov?;
    let rc = c.ratio?;
    let n = fl(a.n);
    let beta = [
        mean(a.sum, n),
        mean(r.den_sum, n),
        mean(c.sum, n),
        mean(rc.pre_den_sum, n),
    ];
    let v = [
        var(a.sum, a.sum_sq, n),
        var(r.den_sum, r.den_sum_sq, n),
        var(c.sum, c.sum_sq, n),
        var(rc.pre_den_sum, rc.pre_den_sum_sq, n),
    ];
    let cv = |sa: f64, sb: f64, sab: f64| cov(sa, sb, sab, n);
    let c_yd = cv(a.sum, r.den_sum, r.num_den_sum);
    let c_yx = cv(a.sum, c.sum, c.sum_xy);
    let c_yz = cv(a.sum, rc.pre_den_sum, rc.num_pre_den_sum);
    let c_dx = cv(r.den_sum, c.sum, rc.den_pre_num_sum);
    let c_dz = cv(r.den_sum, rc.pre_den_sum, rc.den_pre_den_sum);
    let c_xz = cv(c.sum, rc.pre_den_sum, rc.pre_num_pre_den_sum);
    let lambda = [
        [v[0], c_yd, c_yx, c_yz],
        [c_yd, v[1], c_dx, c_dz],
        [c_yx, c_dx, v[2], c_xz],
        [c_yz, c_dz, c_xz, v[3]],
    ];
    Some(RatioParts {
        beta,
        lambda,
        pre_den: rc.pre_den_sum,
        den: r.den_sum,
    })
}

/// ∇ of `R_post − θ R_pre` with respect to the four per-unit means.
fn nabla(beta: &[f64; 4], theta: f64) -> [f64; 4] {
    if beta[1] == 0.0 || beta[3] == 0.0 {
        return [0.0; 4];
    }
    [
        1.0 / beta[1],
        -beta[0] / (beta[1] * beta[1]),
        -theta / beta[3],
        theta * beta[2] / (beta[3] * beta[3]),
    ]
}

fn quad(grad: &[f64; 4], lambda: &[[f64; 4]; 4]) -> f64 {
    bilinear(grad, lambda, 0..4, 0..4, grad)
}

fn analyse_ratio(control: &ArmStats, treat: &ArmStats, cfg: &AnalysisConfig) -> Analysis {
    let plain = || Analysis {
        control: plain_ratio_arm(control),
        treat: plain_ratio_arm(treat),
        flavor: Flavor::Plain,
        pooled_pre: None,
    };
    if !cfg.cuped {
        return plain();
    }
    let (Some(pc), Some(pt)) = (ratio_cuped_parts(control), ratio_cuped_parts(treat)) else {
        return plain();
    };
    let sx = control.cov.map_or(0.0, |c| c.sum) + treat.cov.map_or(0.0, |c| c.sum);
    let (bc, lc, zc, dc) = (pc.beta, pc.lambda, pc.pre_den, pc.den);
    let (bt, lt, zt, dt) = (pt.beta, pt.lambda, pt.pre_den, pt.den);
    let pooled_pre = Some(if zc + zt == 0.0 { 0.0 } else { sx / (zc + zt) });

    // θ from ∇ evaluated at θ = 1.
    let (mut var_pre, mut cov_sum) = (0.0, 0.0);
    for (b, l) in [(&bc, &lc), (&bt, &lt)] {
        let g = nabla(b, 1.0);
        var_pre += bilinear(&g[2..4], l, 2..4, 2..4, &g[2..4]);
        cov_sum += bilinear(&g[2..4], l, 2..4, 0..2, &g[0..2]);
    }
    let theta = if var_pre == 0.0 {
        0.0
    } else {
        -cov_sum / var_pre
    };
    if theta.abs() < RATIO_THETA_EPS {
        let mut p = plain();
        p.pooled_pre = pooled_pre;
        return p;
    }
    let build = |a: &ArmStats, b: [f64; 4], l: [[f64; 4]; 4], z: f64, d: f64| {
        let n = fl(a.n);
        let x = a.cov.map_or(0.0, |c| c.sum);
        let r_post = if d == 0.0 { 0.0 } else { a.sum / d };
        let r_pre = if d == 0.0 || z == 0.0 { 0.0 } else { x / z };
        let grad = nabla(&b, theta);
        ArmCalc {
            n,
            unadj: r_post,
            gb: if d == 0.0 || z == 0.0 {
                0.0
            } else {
                r_post - theta * r_pre
            },
            var: quad(&grad, &l),
            beta: b,
            lambda: l,
            grad,
            ..ArmCalc::default()
        }
    };
    Analysis {
        control: build(control, bc, lc, zc, dc),
        treat: build(treat, bt, lt, zt, dt),
        flavor: Flavor::CupedRatio { theta },
        pooled_pre,
    }
}

// ------------------------------------------------------------------ effects

/// The point estimates and variances of both scales.
struct Scales {
    abs_est: f64,
    abs_var: f64,
    rel_est: f64,
    rel_var: f64,
}

fn sign(x: f64) -> f64 {
    if x < 0.0 { -1.0 } else { 1.0 }
}

fn scales(an: &Analysis) -> Scales {
    let (a, b) = (&an.control, &an.treat);
    let abs_est = b.gb - a.gb;
    let abs_var = b.var / b.n + a.var / a.n;
    let denom = a.unadj.abs();
    let rel_est = abs_est / denom;
    let u2 = a.unadj * a.unadj;
    let rel_var = match an.flavor {
        Flavor::Plain => b.var / (b.n * u2) + a.var * b.unadj * b.unadj / (a.n * u2 * u2),
        Flavor::CupedMean { theta } => {
            let v_trt =
                (b.var_post + theta * theta * b.var_pre - 2.0 * theta * b.cov_pp) / (b.n * u2);
            let c = -b.unadj;
            let v_ctrl = (a.var_post * c * c / u2
                + 2.0 * theta * a.cov_pp * c / a.unadj
                + theta * theta * a.var_pre)
                / (a.n * u2);
            v_trt + v_ctrl
        }
        Flavor::CupedRatio { .. } => {
            if a.unadj == 0.0 || a.beta[1] == 0.0 {
                0.0
            } else {
                let g_abs = abs_est * sign(a.unadj);
                let g = denom;
                let (mu_m, mu_d) = (a.beta[0], a.beta[1]);
                let grad_a = [
                    -(g + g_abs) / mu_d / (g * g),
                    (mu_m * g / (mu_d * mu_d) + mu_m * g_abs / (mu_d * mu_d)) / (g * g),
                    -a.grad[2] / g,
                    -a.grad[3] / g,
                ];
                let grad_b = [b.grad[0] / g, b.grad[1] / g, b.grad[2] / g, b.grad[3] / g];
                quad(&grad_a, &a.lambda) / a.n + quad(&grad_b, &b.lambda) / b.n
            }
        }
    };
    Scales {
        abs_est,
        abs_var,
        rel_est,
        rel_var,
    }
}

fn welch_dof(a: &ArmCalc, b: &ArmCalc) -> f64 {
    let (sa, sb) = (a.var / a.n, b.var / b.n);
    let num = (sa + sb) * (sa + sb);
    let den = sb * sb / (b.n - 1.0) + sa * sa / (a.n - 1.0);
    num / den
}

fn finite(v: f64, field: &str) -> Result<f64, NotComparable> {
    if v.is_finite() {
        Ok(v)
    } else {
        Err(invalid(InputError::NonFinite {
            field: field.to_owned(),
        }))
    }
}

fn effect(
    est: f64,
    variance: f64,
    dof: f64,
    t_total: u64,
    cfg: &AnalysisConfig,
    scale: &str,
) -> Result<Effect, NotComparable> {
    let se = variance.sqrt();
    let alpha = cfg.alpha;
    let chance = dist::norm_cdf(est / se);
    let (ci, p_value, one_sided) = match cfg.mode {
        AnalysisMode::Fixed => {
            let q = dist::t_inv(1.0 - alpha / 2.0, dof);
            let q1 = dist::t_inv(1.0 - alpha, dof);
            (
                (est - q * se, est + q * se),
                2.0 * dist::t_sf((est / se).abs(), dof),
                Some((est - q1 * se, est + q1 * se)),
            )
        }
        AnalysisMode::Sequential { n_star } => {
            #[allow(clippy::cast_precision_loss)]
            let sd = se * (t_total as f64).sqrt();
            (
                sequential::confidence_sequence(est, sd, t_total, n_star, alpha),
                sequential::always_valid_p(est, se, t_total, n_star, alpha),
                None,
            )
        }
    };
    let f = |v: f64, name: &str| finite(v, &format!("{scale}.{name}"));
    Ok(Effect {
        estimate: f(est, "estimate")?,
        se: f(se, "se")?,
        ci: (f(ci.0, "ci_lower")?, f(ci.1, "ci_upper")?),
        p_value: f(p_value, "p_value")?,
        one_sided: match one_sided {
            Some((l, u)) => Some((f(l, "one_sided_lower")?, f(u, "one_sided_upper")?)),
            None => None,
        },
        chance_to_beat_control: f(chance, "chance_to_beat_control")?,
    })
}

fn summary(
    a: &ArmCalc,
    theta: Option<f64>,
    pooled_pre: Option<f64>,
) -> Result<ArmSummary, NotComparable> {
    let adjusted = match (theta, pooled_pre) {
        (Some(t), Some(p)) => a.gb + t * p,
        _ => a.gb,
    };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let n = a.n as u64;
    Ok(ArmSummary {
        n,
        mean: finite(a.unadj, "mean")?,
        adjusted_mean: finite(adjusted, "adjusted_mean")?,
        variance: finite(a.var, "variance")?,
    })
}

/// Compare the treatment arm with the control arm.
///
/// Returns the estimate on the absolute and the relative scale, or says why there is none:
/// invalid input, too little data in an arm, or an effect that is undefined (zero variance, zero
/// unadjusted control mean). Never panics.
///
/// The relative effect is `(m_B - m_A) / |u_A|` with `u_A` the unadjusted control mean, so it
/// keeps the sign of the absolute effect even for a negative control mean.
pub fn compare(control: &ArmStats, treat: &ArmStats, cfg: &AnalysisConfig) -> Comparison {
    validate_config(cfg)?;
    validate_arm(Arm::Control, control, cfg)?;
    validate_arm(Arm::Treatment, treat, cfg)?;
    validate_cuped(control, treat, cfg)?;
    check_thresholds(control, treat, cfg)?;

    let an = match cfg.metric {
        MetricKind::Conversion | MetricKind::Mean => analyse_mean(control, treat, cfg),
        MetricKind::Ratio => analyse_ratio(control, treat, cfg),
    };
    let (a, b) = (&an.control, &an.treat);

    let not_est = |r| Err(NotComparable::NotEstimable(r));
    if a.var <= 0.0 || b.var <= 0.0 {
        return not_est(NotEstimableReason::ZeroVariance);
    }
    if a.unadj == 0.0 {
        return not_est(NotEstimableReason::ZeroControlMean);
    }
    let s = scales(&an);
    if s.abs_var <= 0.0 || s.rel_var <= 0.0 {
        return not_est(NotEstimableReason::ZeroVariance);
    }

    let dof = finite(welch_dof(a, b), "dof")?;
    let t_total = control.n + treat.n;
    let theta = an.flavor.theta();
    Ok(Estimate {
        control: summary(a, theta, an.pooled_pre)?,
        treatment: summary(b, theta, an.pooled_pre)?,
        theta: match theta {
            Some(t) => Some(finite(t, "theta")?),
            None => None,
        },
        dof,
        absolute: effect(s.abs_est, s.abs_var, dof, t_total, cfg, "absolute")?,
        relative: effect(s.rel_est, s.rel_var, dof, t_total, cfg, "relative")?,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::float_cmp)]
mod tests {
    use super::*;
    use crate::confidence_sequence;
    use crate::types::{CovStats, RatioCovStats, RatioStats};

    fn conv(n: u64, c: u64) -> ArmStats {
        #[allow(clippy::cast_precision_loss)]
        let c = c as f64;
        ArmStats {
            n,
            sum: c,
            sum_sq: c,
            cov: None,
            ratio: None,
        }
    }

    /// Arm from raw per-unit data (y, optional pre-period x).
    fn arm(y: &[f64], x: Option<&[f64]>) -> ArmStats {
        ArmStats {
            n: y.len() as u64,
            sum: y.iter().sum(),
            sum_sq: y.iter().map(|v| v * v).sum(),
            cov: x.map(|x| CovStats {
                sum: x.iter().sum(),
                sum_sq: x.iter().map(|v| v * v).sum(),
                sum_xy: x.iter().zip(y).map(|(a, b)| a * b).sum(),
                ratio: None,
            }),
            ratio: None,
        }
    }

    fn data(seed: u64, n: usize, mu: f64, sd: f64) -> Vec<f64> {
        let mut rng = fastrand::Rng::with_seed(seed);
        (0..n)
            .map(|_| {
                // Irwin-Hall approximation of a normal
                let s: f64 = (0..12).map(|_| rng.f64()).sum::<f64>() - 6.0;
                mu + sd * s
            })
            .collect()
    }

    fn cfg(metric: MetricKind) -> AnalysisConfig {
        AnalysisConfig::new(metric)
    }

    #[test]
    fn ab14_worked_example() {
        let e = compare(
            &conv(4812, 196),
            &conv(4790, 221),
            &cfg(MetricKind::Conversion),
        )
        .unwrap();
        assert!((e.relative.estimate - 0.1327).abs() < 5e-5);
        assert!((e.relative.ci.0 - -0.080).abs() < 1e-3);
        assert!((e.relative.ci.1 - 0.346).abs() < 1e-3);
        assert!(e.relative.p_value > 0.05);
        assert!(e.theta.is_none());
        assert!(e.relative.one_sided.is_some());
    }

    #[test]
    fn too_few_units_names_the_arm() {
        let c = cfg(MetricKind::Mean);
        let ok = arm(&data(1, 200, 5.0, 2.0), None);
        let small = arm(&data(2, 99, 5.0, 2.0), None);
        assert_eq!(
            compare(&small, &ok, &c),
            Err(NotComparable::InsufficientData {
                arm: Arm::Control,
                reason: InsufficientReason::TooFewUnits { n: 99, min: 100 }
            })
        );
        assert_eq!(
            compare(&ok, &small, &c),
            Err(NotComparable::InsufficientData {
                arm: Arm::Treatment,
                reason: InsufficientReason::TooFewUnits { n: 99, min: 100 }
            })
        );
        // control is checked first
        assert!(matches!(
            compare(&small, &small, &c),
            Err(NotComparable::InsufficientData {
                arm: Arm::Control,
                ..
            })
        ));
    }

    #[test]
    fn too_few_conversions() {
        let c = cfg(MetricKind::Conversion);
        assert_eq!(
            compare(&conv(1000, 9), &conv(1000, 50), &c),
            Err(NotComparable::InsufficientData {
                arm: Arm::Control,
                reason: InsufficientReason::TooFewConversions {
                    conversions: 9,
                    min: 10
                }
            })
        );
        assert!(matches!(
            compare(&conv(1000, 50), &conv(1000, 9), &c),
            Err(NotComparable::InsufficientData {
                arm: Arm::Treatment,
                ..
            })
        ));
        assert!(compare(&conv(1000, 10), &conv(1000, 10), &c).is_ok());
    }

    fn input_err(r: Comparison) -> InputError {
        match r {
            Err(NotComparable::InvalidInput(e)) => e,
            other => panic!("expected InvalidInput, got {other:?}"),
        }
    }

    #[test]
    fn invalid_input_variants() {
        let y = data(3, 300, 5.0, 2.0);
        let good = arm(&y, None);
        let mean_cfg = cfg(MetricKind::Mean);

        let mut bad = good.clone();
        bad.sum = f64::NAN;
        assert!(matches!(
            input_err(compare(&bad, &good, &mean_cfg)),
            InputError::NonFiniteInput { field } if field == "control.sum"
        ));
        let mut bad = good.clone();
        bad.sum_sq = f64::INFINITY;
        assert!(matches!(
            input_err(compare(&good, &bad, &mean_cfg)),
            InputError::NonFiniteInput { field } if field == "treatment.sum_sq"
        ));
        let mut bad = good.clone();
        bad.sum_sq = -1.0;
        assert!(matches!(
            input_err(compare(&bad, &good, &mean_cfg)),
            InputError::NegativeSumOfSquares { .. }
        ));
        // signed first moments are fine
        let mut neg = good.clone();
        neg.sum = -neg.sum;
        assert!(compare(&neg, &good, &mean_cfg).is_ok());

        let cc = cfg(MetricKind::Conversion);
        assert!(matches!(
            input_err(compare(&conv(100, 0), &conv(1000, 1001), &cc)),
            InputError::ConversionSumOutOfRange { .. }
        ));
        let mut neg_conv = conv(1000, 20);
        neg_conv.sum = -1.0;
        neg_conv.sum_sq = -1.0;
        assert!(matches!(
            input_err(compare(&neg_conv, &conv(1000, 20), &cc)),
            InputError::NegativeSumOfSquares { .. } | InputError::ConversionSumOutOfRange { .. }
        ));
        let mut mismatch = conv(1000, 20);
        mismatch.sum_sq = 21.0;
        assert!(matches!(
            input_err(compare(&conv(1000, 20), &mismatch, &cc)),
            InputError::ConversionSumSqMismatch { .. }
        ));

        // ratio data
        let rc = cfg(MetricKind::Ratio);
        assert_eq!(
            input_err(compare(&good, &good, &rc)),
            InputError::RatioDataMissing { arm: Arm::Control }
        );
        let mut with_ratio = good.clone();
        with_ratio.ratio = Some(RatioStats {
            den_sum: 1.0,
            den_sum_sq: 1.0,
            num_den_sum: 1.0,
        });
        assert_eq!(
            input_err(compare(&good, &with_ratio, &mean_cfg)),
            InputError::RatioDataUnexpected {
                arm: Arm::Treatment
            }
        );
        assert_eq!(
            input_err(compare(&with_ratio, &good, &rc)),
            InputError::RatioDataMissing {
                arm: Arm::Treatment
            }
        );

        // CUPED
        let mut cuped = mean_cfg;
        cuped.cuped = true;
        assert_eq!(
            input_err(compare(&good, &good, &cuped)),
            InputError::CupedWithoutCovariates
        );
        let x = data(4, 300, 9.0, 3.0);
        let with_x = arm(&y, Some(&x));
        assert_eq!(
            input_err(compare(&with_x, &good, &cuped)),
            InputError::CupedDataMissing {
                arm: Arm::Treatment
            }
        );
        let mut ratio_cuped = rc;
        ratio_cuped.cuped = true;
        let mut ra = with_x.clone();
        ra.ratio = Some(RatioStats {
            den_sum: 300.0,
            den_sum_sq: 300.0,
            num_den_sum: ra.sum,
        });
        assert_eq!(
            input_err(compare(&ra, &ra, &ratio_cuped)),
            InputError::CupedDataMissing { arm: Arm::Control }
        );

        // configuration
        for alpha in [0.0, 1.0, -0.1, f64::NAN] {
            let mut c = mean_cfg;
            c.alpha = alpha;
            assert_eq!(
                input_err(compare(&good, &good, &c)),
                InputError::AlphaOutOfRange
            );
        }
        let mut c = mean_cfg;
        c.mode = AnalysisMode::Sequential { n_star: 0 };
        assert_eq!(input_err(compare(&good, &good, &c)), InputError::NStarZero);
        let mut c = mean_cfg;
        c.min_units = 1;
        assert_eq!(
            input_err(compare(&good, &good, &c)),
            InputError::MinUnitsTooSmall
        );
    }

    #[test]
    fn overflow_is_reported_as_non_finite() {
        // control mean 1e-157: the relative variance overflows
        let a = ArmStats {
            n: 1000,
            sum: 1e-154,
            sum_sq: 1.0,
            cov: None,
            ratio: None,
        };
        let b = arm(&data(5, 1000, 3.0, 1.0), None);
        let r = compare(&a, &b, &cfg(MetricKind::Mean));
        assert!(
            matches!(
                r,
                Err(NotComparable::InvalidInput(InputError::NonFinite { .. }))
            ),
            "{r:?}"
        );
    }

    #[test]
    fn not_estimable_cases() {
        let c = cfg(MetricKind::Mean);
        let constant = arm(&[3.0; 200], None);
        let varying = arm(&data(6, 200, 5.0, 2.0), None);
        let zero_var = Err(NotComparable::NotEstimable(
            NotEstimableReason::ZeroVariance,
        ));
        assert_eq!(compare(&constant, &varying, &c), zero_var);
        assert_eq!(compare(&varying, &constant, &c), zero_var);
        // control mean exactly zero with positive variance
        let y: Vec<f64> = (0..300)
            .map(|i| if i % 2 == 0 { 1.0 } else { -1.0 })
            .collect();
        assert_eq!(
            compare(&arm(&y, None), &varying, &c),
            Err(NotComparable::NotEstimable(
                NotEstimableReason::ZeroControlMean
            ))
        );
        // zero conversions in control: zero variance, but below the threshold first
        assert!(matches!(
            compare(
                &conv(1000, 0),
                &conv(1000, 30),
                &cfg(MetricKind::Conversion)
            ),
            Err(NotComparable::InsufficientData { .. })
        ));
        let mut c0 = cfg(MetricKind::Conversion);
        c0.min_conversions = 0;
        assert_eq!(compare(&conv(1000, 0), &conv(1000, 30), &c0), zero_var);
        assert_eq!(compare(&conv(1000, 30), &conv(1000, 1000), &c0), zero_var);
    }

    #[test]
    fn negative_control_mean_and_negative_treatment_sum() {
        let c = cfg(MetricKind::Mean);
        let neg = arm(&data(7, 2000, -10.0, 4.0), None);
        let less = arm(&data(8, 2000, -8.0, 4.0), None);
        let e = compare(&neg, &less, &c).unwrap();
        assert!(e.absolute.estimate > 0.0);
        assert!(e.relative.estimate > 0.0, "relative must use |u_A|");
        let u_a = e.control.mean;
        assert!(u_a < 0.0);
        assert!((e.relative.estimate - e.absolute.estimate / u_a.abs()).abs() < 1e-12);
        // chance to beat control agrees with the sign on both scales
        assert!(e.relative.chance_to_beat_control > 0.5);

        let pos = arm(&data(9, 2000, 5.0, 20.0), None);
        let flipped = arm(&data(10, 2000, -3.0, 20.0), None);
        assert!(flipped.sum < 0.0);
        let e = compare(&pos, &flipped, &c).unwrap();
        assert!(e.absolute.estimate < 0.0);
        assert!((e.relative.estimate - e.absolute.estimate / e.control.mean).abs() < 1e-12);
        assert!(e.relative.ci.0 < e.relative.estimate && e.relative.estimate < e.relative.ci.1);
    }

    fn joint_theta(ya: &[f64], xa: &[f64], yb: &[f64], xb: &[f64]) -> f64 {
        let y: Vec<f64> = ya.iter().chain(yb).copied().collect();
        let x: Vec<f64> = xa.iter().chain(xb).copied().collect();
        let n = y.len() as f64;
        let (my, mx) = (y.iter().sum::<f64>() / n, x.iter().sum::<f64>() / n);
        let cxy: f64 = x
            .iter()
            .zip(&y)
            .map(|(a, b)| (a - mx) * (b - my))
            .sum::<f64>()
            / (n - 1.0);
        let vx: f64 = x.iter().map(|a| (a - mx) * (a - mx)).sum::<f64>() / (n - 1.0);
        cxy / vx
    }

    fn correlated(seed: u64, n: usize, shift: f64) -> (Vec<f64>, Vec<f64>) {
        let x = data(seed, n, 100.0, 30.0);
        let noise = data(seed + 1000, n, 0.0, 10.0);
        let y = x
            .iter()
            .zip(&noise)
            .map(|(a, e)| 0.6 * a + e + shift)
            .collect();
        (x, y)
    }

    #[test]
    fn cuped_pools_theta_over_both_arms_and_adjusts_the_mean() {
        let (xa, ya) = correlated(11, 1500, 0.0);
        let (xb, yb) = correlated(12, 1700, 2.0);
        let mut c = cfg(MetricKind::Mean);
        c.cuped = true;
        let e = compare(&arm(&ya, Some(&xa)), &arm(&yb, Some(&xb)), &c).unwrap();
        let theta = e.theta.unwrap();
        assert!((theta - joint_theta(&ya, &xa, &yb, &xb)).abs() < 1e-12);
        assert!((theta - 0.6).abs() < 0.05);

        // ADR-0072 section 3: adjusted mean = ybar - theta (xbar_j - xbar_pooled)
        let n = (xa.len() + xb.len()) as f64;
        let pooled = (xa.iter().sum::<f64>() + xb.iter().sum::<f64>()) / n;
        for (ys, xs, s) in [(&ya, &xa, &e.control), (&yb, &xb, &e.treatment)] {
            let ybar = ys.iter().sum::<f64>() / ys.len() as f64;
            let xbar = xs.iter().sum::<f64>() / xs.len() as f64;
            assert!((s.adjusted_mean - (ybar - theta * (xbar - pooled))).abs() < 1e-9);
            assert!((s.mean - ybar).abs() < 1e-12);
        }
        // variance reduction against the unadjusted analysis
        let plain = compare(&arm(&ya, None), &arm(&yb, None), &cfg(MetricKind::Mean)).unwrap();
        assert!(e.absolute.se < plain.absolute.se);
    }

    fn zero_residual_arm(sum: f64) -> ArmStats {
        ArmStats {
            n: 100,
            sum,
            sum_sq: sum,
            cov: Some(CovStats {
                sum: 50.0,
                sum_sq: 50.0,
                sum_xy: 25.0,
                ratio: None,
            }),
            ratio: None,
        }
    }

    fn finite_effect(e: &crate::types::Effect) -> bool {
        e.estimate.is_finite()
            && e.se.is_finite()
            && e.ci.0.is_finite()
            && e.ci.1.is_finite()
            && e.p_value.is_finite()
            && e.chance_to_beat_control.is_finite()
    }

    #[test]
    fn cuped_zero_residual_control_mean_is_estimable() {
        let a = zero_residual_arm(25.0);
        for mode in [
            AnalysisMode::Fixed,
            AnalysisMode::Sequential { n_star: 1000 },
        ] {
            let mut c = cfg(MetricKind::Conversion);
            c.cuped = true;
            c.mode = mode;
            let e = compare(&a, &a, &c).unwrap();
            assert!((e.theta.unwrap() - 0.5).abs() < 1e-12);
            assert!((e.control.mean - 0.25).abs() < 1e-12);
            assert!((e.control.adjusted_mean - 0.25).abs() < 1e-12);
            for ef in [&e.absolute, &e.relative] {
                assert!(ef.estimate.abs() < 1e-12);
                assert!(ef.se > 0.0);
                assert!(finite_effect(ef));
            }
        }
    }

    #[test]
    fn cuped_zero_residual_control_mean_relative_uses_the_unadjusted_mean() {
        let mut c = cfg(MetricKind::Conversion);
        c.cuped = true;
        let e = compare(&zero_residual_arm(25.0), &zero_residual_arm(30.0), &c).unwrap();
        assert!(e.absolute.estimate != 0.0);
        assert!((e.relative.estimate - e.absolute.estimate / 0.25).abs() < 1e-12);
        assert!(finite_effect(&e.absolute) && finite_effect(&e.relative));
    }

    #[test]
    fn ratio_cuped_zero_pre_denominator_sum_is_not_estimable() {
        let mut a = ratio_arm(31, 500, 1.0);
        let b = ratio_arm(32, 500, 1.0);
        let mut cv = a.cov.unwrap();
        let mut rc = cv.ratio.unwrap();
        rc.pre_den_sum = 0.0;
        rc.pre_den_sum_sq = 0.0;
        rc.pre_num_pre_den_sum = 0.0;
        rc.num_pre_den_sum = 0.0;
        rc.den_pre_den_sum = 0.0;
        cv.ratio = Some(rc);
        a.cov = Some(cv);
        let mut c = cfg(MetricKind::Ratio);
        c.cuped = true;
        let r = compare(&a, &b, &c);
        assert_eq!(
            r,
            Err(NotComparable::NotEstimable(
                NotEstimableReason::ZeroVariance
            ))
        );
    }

    #[test]
    fn cuped_falls_back_when_the_pre_period_is_constant() {
        let (_, ya) = correlated(13, 400, 0.0);
        let (_, yb) = correlated(14, 400, 1.0);
        let xa = vec![10.0; 400];
        let xb = vec![10.0; 400];
        let mut c = cfg(MetricKind::Mean);
        c.cuped = true;
        let e = compare(&arm(&ya, Some(&xa)), &arm(&yb, Some(&xb)), &c).unwrap();
        assert_eq!(e.theta, None);
        assert_eq!(e.control.adjusted_mean, e.control.mean);
        let plain = compare(&arm(&ya, None), &arm(&yb, None), &cfg(MetricKind::Mean)).unwrap();
        assert!((e.absolute.se - plain.absolute.se).abs() < 1e-12);
        assert!((e.relative.se - plain.relative.se).abs() < 1e-12);
    }

    #[test]
    fn cuped_falls_back_when_the_post_period_is_constant() {
        // joint post variance 0: theta 0, the unadjusted analysis, which has zero variance
        let x = data(15, 300, 5.0, 2.0);
        let ya = vec![4.0; 300];
        let mut c = cfg(MetricKind::Mean);
        c.cuped = true;
        let r = compare(&arm(&ya, Some(&x)), &arm(&ya, Some(&x)), &c);
        assert_eq!(
            r,
            Err(NotComparable::NotEstimable(
                NotEstimableReason::ZeroVariance
            ))
        );
    }

    fn ratio_arm(seed: u64, n: usize, lift: f64) -> ArmStats {
        let mut rng = fastrand::Rng::with_seed(seed);
        let (mut y, mut d, mut x, mut z) = (vec![], vec![], vec![], vec![]);
        for _ in 0..n {
            let u = rng.f64() * 4.0;
            let di = 1.0 + f64::from(rng.u32(0..5));
            let zi = 1.0 + f64::from(rng.u32(0..5));
            let yi = (di * (0.1 + 0.05 * u) * lift + rng.f64()).round();
            let xi = (zi * (0.1 + 0.05 * u) + rng.f64()).round();
            y.push(yi);
            d.push(di);
            x.push(xi);
            z.push(zi);
        }
        let s = |a: &[f64]| a.iter().sum::<f64>();
        let p = |a: &[f64], b: &[f64]| a.iter().zip(b).map(|(a, b)| a * b).sum::<f64>();
        ArmStats {
            n: n as u64,
            sum: s(&y),
            sum_sq: p(&y, &y),
            cov: Some(CovStats {
                sum: s(&x),
                sum_sq: p(&x, &x),
                sum_xy: p(&y, &x),
                ratio: Some(RatioCovStats {
                    pre_den_sum: s(&z),
                    pre_den_sum_sq: p(&z, &z),
                    pre_num_pre_den_sum: p(&x, &z),
                    num_pre_den_sum: p(&y, &z),
                    den_pre_num_sum: p(&d, &x),
                    den_pre_den_sum: p(&d, &z),
                }),
            }),
            ratio: Some(RatioStats {
                den_sum: s(&d),
                den_sum_sq: p(&d, &d),
                num_den_sum: p(&y, &d),
            }),
        }
    }

    #[test]
    fn ratio_cuped_theta_adjusted_mean_and_fallback() {
        let a = ratio_arm(21, 3000, 1.0);
        let b = ratio_arm(22, 3000, 1.1);
        let mut c = cfg(MetricKind::Ratio);
        c.cuped = true;
        let e = compare(&a, &b, &c).unwrap();
        let theta = e.theta.unwrap();
        // pooled pre ratio
        let (ca, cb) = (a.cov.unwrap(), b.cov.unwrap());
        let pooled =
            (ca.sum + cb.sum) / (ca.ratio.unwrap().pre_den_sum + cb.ratio.unwrap().pre_den_sum);
        let r_pre = |s: &ArmStats| {
            let c = s.cov.unwrap();
            c.sum / c.ratio.unwrap().pre_den_sum
        };
        let r_post = |s: &ArmStats| s.sum / s.ratio.unwrap().den_sum;
        let gb = r_post(&a) - theta * r_pre(&a);
        assert!((e.control.adjusted_mean - (gb + theta * pooled)).abs() < 1e-12);
        assert!((e.control.mean - r_post(&a)).abs() < 1e-12);

        // without pre-period variation theta is below 1e-8: plain ratio
        let mut flat_a = a.clone();
        let mut flat_b = b.clone();
        for (arm, s) in [(&mut flat_a, 0), (&mut flat_b, 1)] {
            let n = arm.n as f64;
            let mut cv = arm.cov.unwrap();
            let mut rc = cv.ratio.unwrap();
            // x = 3 and z = 20 for everybody
            cv.sum = 3.0 * n;
            cv.sum_sq = 9.0 * n;
            rc.pre_den_sum = 20.0 * n;
            rc.pre_den_sum_sq = 400.0 * n;
            rc.pre_num_pre_den_sum = 60.0 * n;
            cv.sum_xy = 3.0 * arm.sum;
            rc.num_pre_den_sum = 20.0 * arm.sum;
            rc.den_pre_num_sum = 3.0 * arm.ratio.unwrap().den_sum;
            rc.den_pre_den_sum = 20.0 * arm.ratio.unwrap().den_sum;
            cv.ratio = Some(rc);
            arm.cov = Some(cv);
            let _ = s;
        }
        let e = compare(&flat_a, &flat_b, &c).unwrap();
        assert_eq!(e.theta, None);
        let plain = compare(&a, &b, &cfg(MetricKind::Ratio)).unwrap();
        assert!((e.absolute.se - plain.absolute.se).abs() < 1e-12);
        assert!((e.relative.se - plain.relative.se).abs() < 1e-12);
    }

    #[test]
    fn sequential_interval_is_the_confidence_sequence() {
        for (seed, shift, n_star) in [(31_u64, 0.0, 800_u64), (33, 0.8, 4000), (35, 3.0, 50)] {
            let a = arm(&data(seed, 400, 50.0, 10.0), None);
            let b = arm(&data(seed + 1, 400, 50.0 + shift, 10.0), None);
            let mut c = cfg(MetricKind::Mean);
            c.mode = AnalysisMode::Sequential { n_star };
            let e = compare(&a, &b, &c).unwrap();
            assert!(e.absolute.one_sided.is_none() && e.relative.one_sided.is_none());
            for eff in [e.absolute, e.relative] {
                let (lo, hi) = confidence_sequence(
                    eff.estimate,
                    eff.se * 800.0_f64.sqrt(),
                    800,
                    n_star,
                    c.alpha,
                );
                assert!((eff.ci.0 - lo).abs() < 1e-12 && (eff.ci.1 - hi).abs() < 1e-12);
                let excludes_zero = eff.ci.0 > 0.0 || eff.ci.1 < 0.0;
                assert_eq!(
                    excludes_zero,
                    eff.p_value < c.alpha,
                    "shift {shift}: {eff:?}"
                );
            }
        }
    }

    #[test]
    fn sequential_is_wider_than_fixed() {
        let a = arm(&data(41, 500, 50.0, 10.0), None);
        let b = arm(&data(42, 500, 51.0, 10.0), None);
        let fixed = compare(&a, &b, &cfg(MetricKind::Mean)).unwrap();
        let mut c = cfg(MetricKind::Mean);
        c.mode = AnalysisMode::Sequential { n_star: 1000 };
        let seq = compare(&a, &b, &c).unwrap();
        assert!(seq.absolute.ci.1 - seq.absolute.ci.0 > fixed.absolute.ci.1 - fixed.absolute.ci.0);
        assert!(seq.absolute.p_value >= fixed.absolute.p_value);
    }

    #[test]
    fn estimate_round_trips_through_json() {
        let a = arm(&data(51, 300, 5.0, 2.0), None);
        let b = arm(&data(52, 300, 5.5, 2.0), None);
        for mode in [
            AnalysisMode::Fixed,
            AnalysisMode::Sequential { n_star: 600 },
        ] {
            let mut c = cfg(MetricKind::Mean);
            c.mode = mode;
            let e = compare(&a, &b, &c).unwrap();
            let json = serde_json::to_string(&e).unwrap();
            let back: Estimate = serde_json::from_str(&json).unwrap();
            // serde_json parses floats within 1 ulp unless `float_roundtrip` is on
            let (a, b) = (
                serde_json::to_value(e).unwrap(),
                serde_json::to_value(back).unwrap(),
            );
            assert!(json_close(&a, &b), "{a} vs {b}");
            // the shape survives exactly: a sequential estimate has no one-sided bounds
            assert_eq!(
                back.absolute.one_sided.is_some(),
                mode == AnalysisMode::Fixed
            );
        }
    }

    fn json_close(a: &serde_json::Value, b: &serde_json::Value) -> bool {
        use serde_json::Value::{Array, Null, Number, Object};
        match (a, b) {
            (Number(x), Number(y)) => {
                let (x, y) = (x.as_f64().unwrap(), y.as_f64().unwrap());
                (x - y).abs() <= 1e-14 * x.abs().max(y.abs())
            }
            (Array(x), Array(y)) => {
                x.len() == y.len() && x.iter().zip(y).all(|(a, b)| json_close(a, b))
            }
            (Object(x), Object(y)) => {
                x.len() == y.len()
                    && x.iter()
                        .all(|(k, v)| y.get(k).is_some_and(|w| json_close(v, w)))
            }
            (Null, Null) => true,
            _ => a == b,
        }
    }

    #[test]
    fn welch_dof_between_min_and_sum() {
        let a = arm(&data(61, 200, 5.0, 1.0), None);
        let b = arm(&data(62, 300, 5.0, 4.0), None);
        let e = compare(&a, &b, &cfg(MetricKind::Mean)).unwrap();
        assert!(e.dof > 199.0 && e.dof < 498.0, "{}", e.dof);
    }
}
