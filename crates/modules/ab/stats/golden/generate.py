#!/usr/bin/env python3
"""Golden-vector generator for wrapt-ab-stats (DT8, plan D4/D5, ADR-0072).

Runs the oracles (GrowthBook gbstats at a pinned commit, ssrm-test 0.1.5,
scipy) over deterministic datasets and writes compare/sequential/srm/power/
multiple .json into --out. Run it through regenerate.sh, which builds the
pinned environment; run directly with `python -I generate.py --out DIR`.

Determinism: every dataset comes from numpy.random.default_rng(<case seed>);
no timestamps; stable key order; floats are Python repr; non-finite numbers
are the strings "inf", "-inf", "nan".
"""

import argparse
import json
import math
import os
import sys
from importlib import metadata

import numpy as np
import pandas
import scipy
from scipy import stats as sps
from scipy.optimize import brentq

from gbstats.bayesian.tests import EffectBayesianABTest, EffectBayesianConfig
from gbstats.frequentist.tests import (
    OneSidedTreatmentGreaterTTest,
    OneSidedTreatmentLesserTTest,
    SequentialConfig,
    SequentialTwoSidedTTest,
    TwoSidedTTest,
    sequential_interval_halfwidth,
    sequential_rho,
)
from gbstats.models.settings import DifferenceType  # noqa: F401  (import check)
from gbstats.models.statistics import (
    RatioStatistic,
    RegressionAdjustedRatioStatistic,
    RegressionAdjustedStatistic,
    SampleMeanStatistic,
)
from gbstats.models.tests import BaseConfig  # noqa: F401
from gbstats.frequentist.tests import FrequentistConfig
from gbstats.utils import check_srm
from ssrm_test import constants as ssrm_const
from ssrm_test.ssrm_test import sequential_posteriors

FORMAT_VERSION = 1
GROWTHBOOK_COMMIT = "bddb270089b9a6238a1259e859d164827487db53"


# ---------------------------------------------------------------- encoding


def enc(x):
    """Recursively convert numpy values and encode non-finite floats."""
    if isinstance(x, dict):
        return {k: enc(v) for k, v in x.items()}
    if isinstance(x, (list, tuple)):
        return [enc(v) for v in x]
    if isinstance(x, (bool, np.bool_)):
        return bool(x)
    if isinstance(x, (int, np.integer)):
        return int(x)
    if isinstance(x, (float, np.floating)):
        f = float(x)
        if math.isnan(f):
            return "nan"
        if math.isinf(f):
            return "inf" if f > 0 else "-inf"
        return f
    return x


def meta(oracles):
    m = {
        "format_version": FORMAT_VERSION,
        "generator": "crates/modules/ab/stats/golden/generate.py",
        "oracle": oracles,
        "numpy": np.__version__,
        "scipy": scipy.__version__,
        "pandas": pandas.__version__,
    }
    return m


def gb_oracle():
    return {
        "gbstats": {
            "repository": "https://github.com/growthbook/growthbook",
            "commit": GROWTHBOOK_COMMIT,
            "path": "packages/stats",
        }
    }


def write_file(out, name, meta_obj, cases):
    ids = [c["id"] for c in cases]
    assert len(ids) == len(set(ids)), f"duplicate ids in {name}"
    lines = [json.dumps(enc(c), allow_nan=False) for c in cases]
    text = (
        '{"meta": '
        + json.dumps(enc(meta_obj), allow_nan=False)
        + ',\n"cases": [\n'
        + ",\n".join(lines)
        + "\n]}\n"
    )
    with open(os.path.join(out, name), "w", encoding="utf-8", newline="\n") as f:
        f.write(text)
    print(f"{name}: {len(cases)} cases, {len(text)} bytes")


# ------------------------------------------------------------ data -> sums


def f(x):
    return float(x)


def arm_from(n, y, d=None, x=None, z=None):
    """Sufficient statistics of one arm (plan D4 field names)."""
    y = np.asarray(y, dtype=np.float64)
    arm = {"n": int(n), "sum": f(y.sum()), "sum_sq": f((y * y).sum())}
    arm["cov"] = None
    arm["ratio"] = None
    if d is not None:
        d = np.asarray(d, dtype=np.float64)
        arm["ratio"] = {
            "den_sum": f(d.sum()),
            "den_sum_sq": f((d * d).sum()),
            "num_den_sum": f((y * d).sum()),
        }
    if x is not None:
        x = np.asarray(x, dtype=np.float64)
        cov = {
            "sum": f(x.sum()),
            "sum_sq": f((x * x).sum()),
            "sum_xy": f((y * x).sum()),
            "ratio": None,
        }
        if z is not None:
            z = np.asarray(z, dtype=np.float64)
            cov["ratio"] = {
                "pre_den_sum": f(z.sum()),
                "pre_den_sum_sq": f((z * z).sum()),
                "pre_num_pre_den_sum": f((x * z).sum()),
                "num_pre_den_sum": f((y * z).sum()),
                "den_pre_num_sum": f((d * x).sum()),
                "den_pre_den_sum": f((d * z).sum()),
            }
        arm["cov"] = cov
    return arm


def conv_arm(n, conversions):
    """Conversion arm from counts: sum = sum_sq = conversions."""
    c = float(conversions)
    return {"n": int(n), "sum": c, "sum_sq": c, "cov": None, "ratio": None}


# ------------------------------------------------------- gbstats adaptors


def sm(n, s, ss):
    return SampleMeanStatistic(n=n, sum=s, sum_squares=ss)


def to_gb(arm, metric, cuped):
    n = arm["n"]
    post = sm(n, arm["sum"], arm["sum_sq"])
    if metric in ("conversion", "mean"):
        if not cuped:
            return post
        c = arm["cov"]
        pre = sm(n, c["sum"], c["sum_sq"])
        return RegressionAdjustedStatistic(
            n=n,
            post_statistic=post,
            pre_statistic=pre,
            post_pre_sum_of_products=c["sum_xy"],
            theta=None,
        )
    r = arm["ratio"]
    den = sm(n, r["den_sum"], r["den_sum_sq"])
    if not cuped:
        return RatioStatistic(
            n=n, m_statistic=post, d_statistic=den, m_d_sum_of_products=r["num_den_sum"]
        )
    c = arm["cov"]
    rc = c["ratio"]
    return RegressionAdjustedRatioStatistic(
        n=n,
        m_statistic_post=post,
        d_statistic_post=den,
        m_statistic_pre=sm(n, c["sum"], c["sum_sq"]),
        d_statistic_pre=sm(n, rc["pre_den_sum"], rc["pre_den_sum_sq"]),
        m_post_m_pre_sum_of_products=c["sum_xy"],
        d_post_d_pre_sum_of_products=rc["den_pre_den_sum"],
        m_pre_d_pre_sum_of_products=rc["pre_num_pre_den_sum"],
        m_post_d_post_sum_of_products=r["num_den_sum"],
        m_post_d_pre_sum_of_products=rc["num_pre_den_sum"],
        m_pre_d_post_sum_of_products=rc["den_pre_num_sum"],
        theta=None,
    )


def analyse(case):
    metric, cuped, mode, alpha = (
        case["metric"],
        case["cuped"],
        case["mode"],
        case["alpha"],
    )
    sa = to_gb(case["control"], metric, cuped)
    sb = to_gb(case["treatment"], metric, cuped)
    pair = [(sa, sb)]
    out = {"error": None}
    per_scale = {}
    errors = {}
    base = None
    for scale in ("absolute", "relative"):
        fcfg = FrequentistConfig(difference_type=scale, alpha=alpha)
        two = TwoSidedTTest(pair, fcfg)
        if base is None:
            base = two
        res = two.compute_result()
        if res.errorMessage is not None:
            errors[scale] = res.errorMessage
            continue
        if mode["kind"] == "sequential":
            seq = SequentialTwoSidedTTest(
                pair,
                SequentialConfig(
                    difference_type=scale,
                    alpha=alpha,
                    sequential_tuning_parameter=float(mode["n_star"]),
                ),
            ).compute_result()
            assert seq.errorMessage is None
            ci, p, one_sided = list(seq.ci), seq.pValue, None
        else:
            ci, p = list(res.ci), res.pValue
            g = OneSidedTreatmentGreaterTTest(pair, fcfg).compute_result()
            l = OneSidedTreatmentLesserTTest(pair, fcfg).compute_result()
            one_sided = [g.ci[0], l.ci[1]]
        bayes = EffectBayesianABTest(
            pair, EffectBayesianConfig(difference_type=scale)
        ).compute_result()
        assert bayes.errorMessage is None
        per_scale[scale] = {
            "estimate": two.moments_result.point_estimate,
            "se": two.moments_result.standard_error,
            "ci": ci,
            "p_value": p,
            "one_sided": one_sided,
            "chance_to_win": bayes.chanceToWin,
        }
    if errors:
        # gbstats checks the baseline on both scales, but the relative scale also
        # fails on a zero relative variance: the absolute scale's error is the
        # comparison's error (the Rust crate reports one error per comparison).
        assert "absolute" in errors and not per_scale or "absolute" in errors, (case["id"], errors)
        assert "absolute" in errors, (case["id"], errors)
        out["error"] = errors["absolute"]
        if errors.get("relative") != errors["absolute"]:
            out["error_relative"] = errors.get("relative")
        return out
    a, b = base.stat_a, base.stat_b
    theta = getattr(a, "theta", None)
    if isinstance(a, (RegressionAdjustedStatistic, RegressionAdjustedRatioStatistic)):
        out["theta"] = theta
    else:
        out["theta"] = None
    out["dof"] = base.dof
    pooled = None
    if cuped:
        ca, cb = case["control"]["cov"], case["treatment"]["cov"]
        if metric == "ratio":
            pooled = (ca["sum"] + cb["sum"]) / (
                ca["ratio"]["pre_den_sum"] + cb["ratio"]["pre_den_sum"]
            )
        else:
            pooled = (ca["sum"] + cb["sum"]) / (
                case["control"]["n"] + case["treatment"]["n"]
            )
    out["pooled_pre_mean"] = pooled
    for name, st in (("control", a), ("treatment", b)):
        out[name] = {
            "n": st.n,
            "mean": st.unadjusted_mean,
            "gbstats_mean": st.mean,
            "variance": st.variance,
        }
    out.update(per_scale)
    return out


# ---------------------------------------------------------- compare cases

COMPARE = []
_seed = [1000]


def new_rng():
    _seed[0] += 1
    return np.random.default_rng(_seed[0])


def add(cid, desc, metric, cuped, mode, alpha, control, treatment):
    case = {
        "id": cid,
        "description": desc,
        "metric": metric,
        "cuped": cuped,
        "mode": mode,
        "alpha": alpha,
        "control": control,
        "treatment": treatment,
    }
    COMPARE.append(case)
    return case


FIXED = {"kind": "fixed"}


def seq(n_star):
    return {"kind": "sequential", "n_star": int(n_star)}


def conv_case(cid, desc, na, pa, nb, pb, alpha=0.05, mode=FIXED):
    r = new_rng()
    ca = r.binomial(na, pa)
    cb = r.binomial(nb, pb)
    return add(cid, desc, "conversion", False, mode, alpha, conv_arm(na, ca), conv_arm(nb, cb))


def revenue_like(r, n, p_pay, mu, sigma, shift=1.0):
    pay = r.random(n) < p_pay
    vals = np.exp(r.normal(mu, sigma, n)) * shift
    return np.where(pay, vals, 0.0)


def mean_case(cid, desc, gen_a, gen_b, na, nb, alpha=0.05, mode=FIXED):
    r = new_rng()
    ya, yb = gen_a(r, na), gen_b(r, nb)
    return add(cid, desc, "mean", False, mode, alpha, arm_from(na, ya), arm_from(nb, yb))


def ratio_data(r, n, kind, lift=1.0):
    if kind == "ctr":  # clicks per pageview
        d = 1 + r.poisson(4.0, n)
        y = r.binomial(d, min(0.9, 0.08 * lift))
    else:  # revenue per order
        d = r.poisson(1.6, n)
        y = np.array([np.exp(r.normal(3.2, 0.8, k)).sum() * lift for k in d])
    return y.astype(np.float64), d.astype(np.float64)


def ratio_case(cid, desc, kind, na, nb, lift, alpha=0.05, mode=FIXED):
    r = new_rng()
    ya, da = ratio_data(r, na, kind)
    yb, db = ratio_data(r, nb, kind, lift)
    return add(
        cid, desc, "ratio", False, mode, alpha,
        arm_from(na, ya, d=da), arm_from(nb, yb, d=db),
    )


def pre_post(r, n, rho, mu_x=100.0, sd_x=30.0, mu_y=50.0, sd_y=20.0, shift=0.0):
    x = r.normal(mu_x, sd_x, n)
    zx = (x - mu_x) / sd_x
    y = mu_y + sd_y * (rho * zx + math.sqrt(1 - rho**2) * r.normal(0, 1, n)) + shift
    return x, y


def cuped_mean_case(cid, desc, rho, na, nb, shift, alpha=0.05, mode=FIXED, const_pre=False):
    r = new_rng()
    xa, ya = pre_post(r, na, rho)
    xb, yb = pre_post(r, nb, rho, shift=shift)
    if const_pre:
        xa, xb = np.full(na, 10.0), np.full(nb, 10.0)
    return add(
        cid, desc, "mean", True, mode, alpha,
        arm_from(na, ya, x=xa), arm_from(nb, yb, x=xb),
    )


def cuped_conv_data(r, n, rho, base_rate, lift=1.0):
    x = r.normal(0, 1, n)
    latent = rho * x + math.sqrt(1 - rho**2) * r.normal(0, 1, n)
    thr = sps.norm.ppf(1 - min(0.95, base_rate * lift))
    y = (latent > thr).astype(np.float64)
    return 20.0 + 5.0 * x, y


def cuped_conv_case(cid, desc, rho, na, nb, rate, lift, alpha=0.05, mode=FIXED, const_pre=False):
    r = new_rng()
    xa, ya = cuped_conv_data(r, na, rho, rate)
    xb, yb = cuped_conv_data(r, nb, rho, rate, lift)
    if const_pre:
        xa, xb = np.full(na, 7.0), np.full(nb, 7.0)
    return add(
        cid, desc, "conversion", True, mode, alpha,
        arm_from(na, ya, x=xa), arm_from(nb, yb, x=xb),
    )


def cuped_ratio_data(r, n, rho, lift=1.0, const_pre=False):
    # pre-period clicks/pageviews correlated with the post-period ones
    u = r.gamma(2.0, 2.0, n)  # latent engagement
    z = 1 + r.poisson(0.5 * u + 1.0)
    d = 1 + r.poisson((rho * u + (1 - rho) * 2.0) + 1.0)
    p = np.clip(0.04 + 0.01 * u, 0.0, 0.9)
    x = r.binomial(z, p)
    y = r.binomial(d, np.clip(p * lift, 0.0, 0.95))
    if const_pre:
        x = np.full(n, 3)
        z = np.full(n, 20)
    return (y.astype(float), d.astype(float), x.astype(float), z.astype(float))


def cuped_ratio_case(cid, desc, rho, na, nb, lift, alpha=0.05, mode=FIXED, const_pre=False):
    r = new_rng()
    ya, da, xa, za = cuped_ratio_data(r, na, rho, const_pre=const_pre)
    yb, db, xb, zb = cuped_ratio_data(r, nb, rho, lift, const_pre=const_pre)
    return add(
        cid, desc, "ratio", True, mode, alpha,
        arm_from(na, ya, d=da, x=xa, z=za), arm_from(nb, yb, d=db, x=xb, z=zb),
    )


def build_compare():
    # ---- conversions, fixed
    add(
        "conv-ab14-prd", "PRD AB-14 worked example: 196/4,812 vs 221/4,790",
        "conversion", False, FIXED, 0.05, conv_arm(4812, 196), conv_arm(4790, 221),
    )
    rows = [
        (0.005, 20000, 20000, 1.20),
        (0.005, 8000, 12000, 0.80),
        (0.15, 100, 100, 2.00),
        (0.02, 5000, 5000, 1.00),
        (0.02, 50000, 50000, 1.06),
        (0.0407, 3000, 3000, 1.10),
        (0.0407, 9000, 4500, 1.25),
        (0.0407, 200000, 200000, 1.02),
        (0.10, 1200, 1200, 1.15),
        (0.10, 600, 3000, 0.85),
        (0.25, 2500, 2500, 1.08),
        (0.25, 150, 400, 1.40),
        (0.40, 10000, 10000, 0.97),
        (0.40, 800, 800, 1.30),
        (0.60, 4000, 4000, 1.05),
        (0.60, 120, 120, 0.70),
        (0.15, 100000, 100000, 1.01),
    ]
    for i, (p, na, nb, lift) in enumerate(rows):
        conv_case(
            f"conv-fixed-{i+1:02d}",
            f"conversion {p:.3%} control, lift x{lift}, n {na}/{nb}",
            na, p, nb, min(0.99, p * lift),
        )
    for i, (p, na, nb, lift) in enumerate([(0.05, 4000, 4000, 1.2), (0.3, 2000, 2500, 0.9), (0.01, 30000, 30000, 1.15)]):
        conv_case(f"conv-alpha10-{i+1}", f"conversion at alpha 0.10, {p:.0%} control", na, p, nb, p * lift, alpha=0.10)

    # ---- means, fixed
    normal = lambda mu, sd: (lambda r, n: r.normal(mu, sd, n))
    heavy = lambda s: (lambda r, n: np.exp(r.normal(1.0, s, n)))
    rev = lambda p, shift=1.0: (lambda r, n: revenue_like(r, n, p, 3.0, 1.0, shift))
    mean_rows = [
        ("normal-01", "normal means 50 vs 51, sd 20", normal(50, 20), normal(51, 20), 2000, 2000),
        ("normal-02", "normal means 50 vs 50, unequal n", normal(50, 20), normal(50, 20), 400, 1500),
        ("normal-03", "normal means large effect", normal(10, 3), normal(12, 3.5), 150, 180),
        ("normal-04", "normal means huge n", normal(200, 80), normal(201, 80), 200000, 200000),
        ("normal-05", "normal means different spreads", normal(30, 5), normal(31, 15), 3000, 3000),
        ("rev-01", "revenue-like 10% payers, +10% on payers", rev(0.10), rev(0.10, 1.10), 5000, 5000),
        ("rev-02", "revenue-like 10% payers, same", rev(0.10), rev(0.10), 20000, 20000),
        ("rev-03", "revenue-like 8% vs 10% payers", rev(0.08), rev(0.10), 10000, 12000),
        ("rev-04", "revenue-like 10% payers, small n", rev(0.10), rev(0.10, 1.4), 600, 700),
        ("rev-05", "revenue-like 10% payers, 100k", rev(0.10), rev(0.105), 100000, 100000),
        ("rev-06", "revenue-like 12% payers unequal n", rev(0.12), rev(0.12, 0.9), 8000, 3000),
        ("heavy-01", "log-normal sigma 1.5", heavy(1.5), heavy(1.5), 4000, 4000),
        ("heavy-02", "log-normal sigma 2.0 vs 2.1", heavy(2.0), heavy(2.1), 6000, 6000),
        ("heavy-03", "log-normal sigma 2.5", heavy(2.5), heavy(2.5), 20000, 20000),
        ("heavy-04", "pareto tail (alpha 2.2)", lambda r, n: r.pareto(2.2, n) * 10, lambda r, n: r.pareto(2.1, n) * 10, 5000, 5000),
        ("signed-01", "signed values, positive control mean", normal(5, 20), normal(8, 20), 3000, 3000),
        ("signed-02", "positive control mean and NEGATIVE treatment sum", normal(5, 20), normal(-3, 20), 2000, 2000),
        ("signed-03", "NEGATIVE control mean, treatment less negative", normal(-8, 30), normal(-5, 30), 2500, 2500),
        ("signed-04", "negative control mean and negative treatment mean", normal(-20, 10), normal(-25, 10), 500, 700),
        ("signed-05", "tiny positive control mean, large variance", normal(0.3, 15), normal(0.8, 15), 10000, 10000),
    ]
    for cid, desc, ga, gb, na, nb in mean_rows:
        mean_case("mean-" + cid, desc, ga, gb, na, nb)
    mean_case("mean-alpha10-01", "normal means at alpha 0.10", normal(50, 20), normal(52, 20), 1500, 1500, alpha=0.10)
    mean_case("mean-alpha10-02", "revenue-like at alpha 0.10", rev(0.1), rev(0.1, 1.2), 7000, 7000, alpha=0.10)

    # ---- ratios, fixed
    ratio_rows = [
        ("ctr-01", "clicks per pageview, lift x1.05", "ctr", 3000, 3000, 1.05),
        ("ctr-02", "clicks per pageview, no lift, unequal n", "ctr", 2000, 5000, 1.0),
        ("ctr-03", "clicks per pageview, lift x1.5, small n", "ctr", 150, 200, 1.5),
        ("ctr-04", "clicks per pageview, 100k", "ctr", 100000, 100000, 1.01),
        ("ctr-05", "clicks per pageview, drop x0.9", "ctr", 8000, 8000, 0.9),
        ("rpo-01", "revenue per order, lift x1.08", "rpo", 4000, 4000, 1.08),
        ("rpo-02", "revenue per order, no lift", "rpo", 6000, 3000, 1.0),
        ("rpo-03", "revenue per order, small n", "rpo", 200, 250, 1.3),
        ("rpo-04", "revenue per order, drop x0.85", "rpo", 12000, 12000, 0.85),
    ]
    for cid, desc, kind, na, nb, lift in ratio_rows:
        ratio_case("ratio-" + cid, desc, kind, na, nb, lift)
    ratio_case("ratio-alpha10-01", "clicks per pageview at alpha 0.10", "ctr", 3000, 3000, 1.1, alpha=0.10)
    ratio_case("ratio-alpha10-02", "revenue per order at alpha 0.10", "rpo", 4000, 4000, 1.1, alpha=0.10)

    # ---- CUPED mean
    for i, rho in enumerate([0.0, 0.1, 0.3, 0.5, 0.7, 0.9]):
        cuped_mean_case(f"cuped-mean-rho{int(rho*10)}", f"CUPED mean, correlation about {rho}", rho, 3000, 3000, 1.0)
    cuped_mean_case("cuped-mean-unequal", "CUPED mean, rho 0.6, unequal n", 0.6, 1200, 4000, 1.5)
    cuped_mean_case("cuped-mean-small", "CUPED mean, rho 0.8, 120/150 units", 0.8, 120, 150, 3.0)
    cuped_mean_case("cuped-mean-big", "CUPED mean, rho 0.5, 100k each", 0.5, 100000, 100000, 0.3)
    cuped_mean_case("cuped-mean-alpha10", "CUPED mean at alpha 0.10", 0.6, 2500, 2500, 1.0, alpha=0.10)
    cuped_mean_case("cuped-mean-theta0", "CUPED mean with a constant pre-period: theta = 0 fallback", 0.5, 2000, 2000, 1.0, const_pre=True)

    # ---- CUPED conversion
    for i, rho in enumerate([0.0, 0.2, 0.4, 0.6, 0.8]):
        cuped_conv_case(f"cuped-conv-rho{int(rho*10)}", f"CUPED conversion, latent correlation {rho}", rho, 6000, 6000, 0.12, 1.15)
    cuped_conv_case("cuped-conv-unequal", "CUPED conversion, unequal n", 0.5, 2000, 7000, 0.2, 1.1)
    cuped_conv_case("cuped-conv-small", "CUPED conversion, 150/180 units", 0.7, 150, 180, 0.3, 1.3)
    cuped_conv_case("cuped-conv-alpha10", "CUPED conversion at alpha 0.10", 0.5, 5000, 5000, 0.08, 1.2, alpha=0.10)
    cuped_conv_case("cuped-conv-theta0", "CUPED conversion with a constant pre-period: theta = 0 fallback", 0.5, 3000, 3000, 0.1, 1.2, const_pre=True)

    # ---- ratio CUPED
    for i, rho in enumerate([0.0, 0.4, 0.8]):
        cuped_ratio_case(f"cuped-ratio-rho{int(rho*10)}", f"ratio CUPED, correlation parameter {rho}", rho, 4000, 4000, 1.05)
    cuped_ratio_case("cuped-ratio-unequal", "ratio CUPED, unequal n", 0.6, 1500, 5000, 1.1)
    cuped_ratio_case("cuped-ratio-small", "ratio CUPED, 200/250 units", 0.6, 200, 250, 1.3)
    cuped_ratio_case("cuped-ratio-alpha10", "ratio CUPED at alpha 0.10", 0.6, 3000, 3000, 1.08, alpha=0.10)
    cuped_ratio_case("cuped-ratio-fallback", "ratio CUPED with constant pre-period: |theta| < 1e-8 fallback to plain ratio", 0.5, 3000, 3000, 1.1, const_pre=True)

    # ---- more coverage: conversions, means, ratios, CUPED
    more_conv = [
        (0.008, 15000, 15000, 1.30), (0.008, 60000, 60000, 1.00), (0.03, 700, 900, 2.00),
        (0.0407, 4812, 4790, 1.00), (0.12, 25000, 5000, 1.05), (0.35, 300, 300, 1.20),
        (0.50, 20000, 20000, 1.02), (0.55, 1000, 1000, 0.90), (0.12, 100, 100, 1.80),
        (0.06, 80000, 80000, 1.03),
    ]
    for i, (p, na, nb, lift) in enumerate(more_conv):
        conv_case(f"conv-extra-{i+1:02d}", f"conversion {p:.3%} control, lift x{lift}, n {na}/{nb}", na, p, nb, min(0.99, p * lift))
    mean_case("mean-extra-01", "normal means, treatment variance 4x control", normal(40, 10), normal(41, 20), 1000, 1000)
    mean_case("mean-extra-02", "revenue-like 5% payers, 50k", rev(0.05), rev(0.05, 1.1), 50000, 50000)
    mean_case("mean-extra-03", "revenue-like 20% payers, unequal n", rev(0.20), rev(0.21), 3000, 9000)
    mean_case("mean-extra-04", "uniform values 0..100", lambda r, n: r.uniform(0, 100, n), lambda r, n: r.uniform(0, 102, n), 2500, 2500)
    mean_case("mean-extra-05", "poisson counts per user", lambda r, n: r.poisson(3.2, n).astype(float), lambda r, n: r.poisson(3.4, n).astype(float), 4000, 4000)
    mean_case("mean-extra-06", "signed: net change around zero, positive control mean", normal(1.5, 40), normal(-1.0, 40), 6000, 6000)
    mean_case("mean-extra-07", "signed: negative control mean, treatment sign flips", normal(-2.0, 25), normal(1.0, 25), 4000, 4000)
    mean_case("mean-extra-08", "normal means, 100 units each", normal(5, 2), normal(5.6, 2), 100, 100)
    ratio_case("ratio-extra-01", "clicks per pageview, unequal n, drop x0.95", "ctr", 7000, 2000, 0.95)
    ratio_case("ratio-extra-02", "revenue per order, 50k, lift x1.02", "rpo", 50000, 50000, 1.02)
    ratio_case("ratio-extra-03", "clicks per pageview, 120/140 units", "ctr", 120, 140, 1.4)
    ratio_case("ratio-extra-04", "revenue per order, unequal n", "rpo", 1500, 6000, 1.12)
    cuped_mean_case("cuped-mean-neg-shift", "CUPED mean, rho 0.7, negative treatment shift", 0.7, 4000, 4000, -2.0)
    cuped_mean_case("cuped-mean-null", "CUPED mean, rho 0.4, no effect", 0.4, 2500, 2500, 0.0)
    cuped_conv_case("cuped-conv-null", "CUPED conversion, no effect", 0.4, 5000, 5000, 0.15, 1.0)
    cuped_conv_case("cuped-conv-big", "CUPED conversion, 100k each", 0.6, 100000, 100000, 0.05, 1.04)
    cuped_ratio_case("cuped-ratio-null", "ratio CUPED, no effect", 0.5, 3000, 3000, 1.0)
    cuped_ratio_case("cuped-ratio-big", "ratio CUPED, 60k each", 0.7, 60000, 60000, 1.02)

    # ---- sequential (n_star at 0.5x, 1x, 2x of n_A + n_B)
    for tag, build in (
        ("conv", lambda c, m: conv_case(c, "sequential conversion 4%", 5000, 0.04, 5000, 0.045, mode=m)),
        ("mean", lambda c, m: mean_case(c, "sequential normal mean", normal(50, 20), normal(51.5, 20), 2500, 2500, mode=m)),
        ("rev", lambda c, m: mean_case(c, "sequential revenue-like", rev(0.1), rev(0.1, 1.15), 4000, 4000, mode=m)),
        ("ratio", lambda c, m: ratio_case(c, "sequential clicks per pageview", "ctr", 3000, 3000, 1.06, mode=m)),
    ):
        total = {"conv": 10000, "mean": 5000, "rev": 8000, "ratio": 6000}[tag]
        for mult, mname in ((0.5, "half"), (1.0, "one"), (2.0, "two")):
            build(f"seq-{tag}-{mname}", seq(int(total * mult)))
    for mult, mname in ((0.5, "half"), (2.0, "two")):
        cuped_mean_case(f"seq-cuped-mean-{mname}", "sequential CUPED mean", 0.6, 3000, 3000, 1.0, mode=seq(int(6000 * mult)))
    cuped_conv_case("seq-cuped-conv-one", "sequential CUPED conversion", 0.5, 4000, 4000, 0.1, 1.2, mode=seq(8000))
    cuped_ratio_case("seq-cuped-ratio-one", "sequential ratio CUPED", 0.6, 3000, 3000, 1.08, mode=seq(6000))
    conv_case("seq-conv-alpha10", "sequential conversion at alpha 0.10", 6000, 0.05, 6000, 0.055, alpha=0.10, mode=seq(12000))
    conv_case("seq-conv-null", "sequential conversion, no true effect", 8000, 0.05, 8000, 0.05, mode=seq(16000))

    # ---- error cases
    r = new_rng()
    add("err-zero-var-mean", "all-zero control for a mean metric, n=200", "mean", False, FIXED, 0.05,
        arm_from(200, np.zeros(200)), arm_from(200, r.normal(5, 2, 200)))
    r = new_rng()
    add("err-zero-var-treatment", "all-zero treatment for a mean metric", "mean", False, FIXED, 0.05,
        arm_from(300, r.normal(5, 2, 300)), arm_from(300, np.zeros(300)))
    add("err-zero-conv-control", "no conversions in control", "conversion", False, FIXED, 0.05,
        conv_arm(1000, 0), conv_arm(1000, 25))
    add("err-all-convert", "every unit converts in treatment", "conversion", False, FIXED, 0.05,
        conv_arm(500, 40), conv_arm(500, 500))
    y0 = np.array([1.0, -1.0] * 150)
    r = new_rng()
    add("err-zero-control-mean", "control mean exactly zero with positive variance", "mean", False, FIXED, 0.05,
        arm_from(300, y0), arm_from(300, r.normal(1, 2, 300)))
    r = new_rng()
    yb, db = ratio_data(r, 300, "ctr", 1.1)
    add("err-ratio-zero-num-control", "ratio with an all-zero numerator in control", "ratio", False, FIXED, 0.05,
        arm_from(300, np.zeros(300), d=np.ones(300)), arm_from(300, yb, d=db))
    add("err-ratio-zero-den-control", "ratio with an all-zero denominator in control", "ratio", False, FIXED, 0.05,
        arm_from(300, np.zeros(300), d=np.zeros(300)), arm_from(300, yb, d=db))
    add("err-zero-var-seq", "zero variance, sequential mode", "mean", False, seq(400), 0.05,
        arm_from(200, np.zeros(200)), arm_from(200, np.ones(200) * 3 + np.arange(200) % 2))


# ---------------------------------------------------------- sequential.json


def build_sequential():
    grid = [
        # est, sd, t, n_star, alpha
        (0.0, 1.0, 100, 10000, 0.05),
        (0.0, 1.0, 1000, 10000, 0.05),
        (0.0, 1.0, 5000, 10000, 0.05),
        (0.0, 1.0, 10000, 10000, 0.05),
        (0.0, 1.0, 20000, 10000, 0.05),
        (0.0, 1.0, 100000, 10000, 0.05),
        (0.0, 1.0, 1000000, 10000, 0.05),
        (0.5, 2.0, 200, 5000, 0.01),
        (0.5, 2.0, 2500, 5000, 0.01),
        (0.5, 2.0, 5000, 5000, 0.01),
        (0.5, 2.0, 50000, 5000, 0.01),
        (-1.25, 3.5, 300, 20000, 0.10),
        (-1.25, 3.5, 20000, 20000, 0.10),
        (-1.25, 3.5, 400000, 20000, 0.10),
        (0.02, 0.4, 150, 150, 0.05),
        (0.02, 0.4, 150, 1500, 0.05),
        (0.02, 0.4, 1500, 150, 0.05),
        (0.1, 0.9, 10000, 10000, 0.01),
        (0.1, 0.9, 10000, 10000, 0.10),
        (0.1, 0.9, 10000, 1000, 0.05),
        (0.1, 0.9, 10000, 100000, 0.05),
        (12.0, 40.0, 4000, 8000, 0.05),
        (12.0, 40.0, 8000, 8000, 0.05),
        (12.0, 40.0, 16000, 8000, 0.05),
        (0.0, 0.2, 2, 1000, 0.05),
        (0.0, 0.2, 10, 1000, 0.05),
        (0.0, 0.2, 1, 100, 0.05),
        (3.0, 0.0, 1000, 1000, 0.05),
        (0.3, 1.0, 500, 50, 0.001),
        (0.3, 1.0, 5000, 50000, 0.001),
    ]
    cases = []
    for i, (est, sd, t, n_star, alpha) in enumerate(grid):
        rho = float(sequential_rho(alpha, n_star))
        hw = float(sequential_interval_halfwidth(s2=sd**2, n=t, sequential_tuning_parameter=n_star, alpha=alpha))
        cases.append({
            "id": f"cs-{i+1:02d}",
            "est": est, "sd": sd, "t": t, "n_star": n_star, "alpha": alpha,
            "expected": {"lower": est - hw, "upper": est + hw, "rho": rho, "halfwidth": hw},
        })
    return cases


# ------------------------------------------------------------------ srm.json


def build_srm():
    chi = []
    rows = [
        ("balanced-2", [5000, 5000], [1, 1]),
        ("balanced-2-odd", [5003, 4997], [0.5, 0.5]),
        ("mild-2", [5150, 4850], [1, 1]),
        ("mild-2-large", [50500, 49500], [0.5, 0.5]),
        ("strong-2", [5600, 4400], [1, 1]),
        ("strong-2-large", [550000, 450000], [1, 1]),
        ("unequal-20-80", [2010, 7990], [20, 80]),
        ("unequal-20-80-mismatch", [2300, 7700], [0.2, 0.8]),
        ("thirds", [3340, 3330, 3330], [1 / 3, 1 / 3, 1 / 3]),
        ("thirds-mismatch", [3500, 3300, 3200], [1.0, 1.0, 1.0]),
        ("three-unequal", [5100, 3050, 1850], [0.5, 0.3, 0.2]),
        ("four-balanced", [2500, 2490, 2510, 2500], [1, 1, 1, 1]),
        ("four-mismatch", [2800, 2400, 2400, 2400], [1, 1, 1, 1]),
        ("five-mismatch", [1000, 1000, 1000, 1000, 1400], [1, 1, 1, 1, 1]),
        ("five-unequal", [4000, 1000, 1000, 2000, 2000], [4, 1, 1, 2, 2]),
        ("tiny", [3, 7], [1, 1]),
        ("zero-total", [0, 0], [1, 1]),
        ("zero-total-3", [0, 0, 0], [0.5, 0.25, 0.25]),
        ("one-empty-arm", [10000, 0], [1, 1]),
    ]
    for cid, obs, w in rows:
        chi.append({
            "id": "chi2-" + cid, "observed": obs, "weights": w,
            "expected": {"p_value": float(check_srm(obs, w))},
        })

    seqc = []

    def stream(cid, weights, batches, alpha=0.001):
        wn = np.array(weights, dtype=float)
        wn = wn / wn.sum()
        post = sequential_posteriors([list(map(int, b)) for b in batches], wn)
        last = post[-1]
        logbf = float(last[ssrm_const.LOG_BAYES_FACTOR])
        bf_p = 1.0 if logbf <= 0 else min(1.0, math.exp(-logbf))
        seqc.append({
            "id": "srm-" + cid,
            "weights": weights,
            "batches": [list(map(int, b)) for b in batches],
            "cumulative": [int(v) for v in np.sum(batches, axis=0)],
            "alpha": alpha,
            "expected": {
                "log_bayes_factor": logbf,
                "bayes_factor_p_value": bf_p,
                "ssrm_running_p_value": float(last[ssrm_const.P_VALUE]),
                "alert": bool(logbf >= math.log(1 / alpha)),
            },
        })

    def daily(seed, weights, days, per_day, true=None):
        r = np.random.default_rng(seed)
        p = np.array(true if true is not None else weights, dtype=float)
        p = p / p.sum()
        return [r.multinomial(per_day, p) for _ in range(days)]

    stream("bal2-30d", [1, 1], daily(501, [1, 1], 30, 2000))
    stream("bal3-30d", [1, 1, 1], daily(502, [1, 1, 1], 30, 3000))
    stream("bal4-14d", [1, 1, 1, 1], daily(503, [1, 1, 1, 1], 14, 4000))
    stream("bal2-1d", [1, 1], daily(504, [1, 1], 1, 800))
    stream("mild-2-30d", [1, 1], daily(505, [1, 1], 30, 20000, true=[50.5, 49.5]))
    stream("mild-2-7d-small", [1, 1], daily(506, [1, 1], 7, 1000, true=[50.5, 49.5]))
    stream("strong-2-14d", [1, 1], daily(507, [1, 1], 14, 3000, true=[55, 45]))
    stream("strong-3-10d", [1, 1, 1], daily(508, [1, 1, 1], 10, 3000, true=[0.4, 0.3, 0.3]))
    stream("unequal-20-80", [20, 80], daily(509, [20, 80], 21, 5000))
    stream("unequal-20-80-mismatch", [20, 80], daily(510, [20, 80], 21, 5000, true=[24, 76]))
    stream("unequal-3-arm", [0.5, 0.3, 0.2], daily(511, [0.5, 0.3, 0.2], 28, 2500))
    stream("large-550k-450k", [1, 1], [[55000, 45000]] * 10)
    stream("large-exact", [1, 1], [[250000, 250000]] * 4)
    stream("large-3-arm-shift", [1, 1, 1], [[40000, 30000, 30000]] * 12)
    stream("single-batch-mismatch", [1, 1], [[1200, 800]])
    return chi, seqc


# ----------------------------------------------------------------- power.json


def power_plan(cfg):
    w = np.array(cfg["weights"], dtype=float)
    w = w / w.sum()
    k = len(w)
    alpha_adj = cfg["alpha"] / (k - 1)
    z = float(sps.norm.ppf(1 - alpha_adj / 2) + sps.norm.ppf(cfg["power"]))
    rho = cfg["cuped_correlation"]
    shrink = 1.0 - (rho**2 if rho is not None else 0.0)
    metric = cfg["metric"]
    if "conversion" in metric:
        p1 = metric["conversion"]["baseline"]

        def variances(m):
            p2 = p1 * (1 + m)
            return p1 * (1 - p1) * shrink, p2 * (1 - p2) * shrink

        def delta(m):
            return m * p1
    else:
        mean = metric["continuous"]["mean"]
        var = metric["continuous"]["variance"]

        def variances(m):
            return var * shrink, var * shrink

        def delta(m):
            return m * abs(mean)

    target = cfg["target"]
    if "mde" in target:
        m = target["mde"]
        sa, sb = variances(m)
        d = delta(m)
        n_j = [z * z * (sa / w[0] + sb / w[j]) / (d * d) for j in range(1, k)]
        total_n = max(n_j)
        units = [int(math.ceil(total_n * wi)) for wi in w]
    else:
        total_n = target["total_units"]
        units = [int(math.floor(total_n * wi)) for wi in w]
    total = sum(units)

    # MDE at units_per_arm, worst over treatments
    mdes = []
    for j in range(1, k):
        if "conversion" in metric:

            def g(r, j=j):
                p2 = p1 * (1 + r)
                return z * math.sqrt((p1 * (1 - p1) / units[0] + p2 * (1 - p2) / units[j]) * shrink) - p1 * r

            hi = 1 / p1 - 1
            if g(hi) > 0:
                mdes.append(None)
            else:
                mdes.append(brentq(g, 1e-12, hi, xtol=1e-15, rtol=4 * np.finfo(float).eps, maxiter=500))
        else:
            sa, sb = variances(0.0)
            mdes.append(z * math.sqrt(sa / units[0] + sb / units[j]) / abs(mean))
    mde = None if any(v is None for v in mdes) else max(mdes)

    elig = cfg["eligible_units_per_day"]
    days = max(7, 7 * math.ceil(math.ceil(total / elig) / 7))
    return {
        "units_per_arm": units,
        "total_units": total,
        "duration_days": days,
        "mde_relative": mde,
        "exceeds_max_duration": days > cfg["max_duration_days"],
    }


def build_power():
    def conv(base):
        return {"conversion": {"baseline": base}}

    def cont(mean, var):
        return {"continuous": {"mean": mean, "variance": var}}

    def cfg(metric, target, weights=(1, 1), rho=None, elig=1000, maxd=42, alpha=0.05, power=0.8):
        return {
            "metric": metric, "target": target, "alpha": alpha, "power": power,
            "weights": list(weights), "cuped_correlation": rho,
            "eligible_units_per_day": elig, "max_duration_days": maxd,
        }

    rows = [
        ("prd-mde13", "PRD example: baseline 0.0407, MDE 13%, 690 eligible per day", cfg(conv(0.0407), {"mde": 0.13}, elig=690)),
        ("prd-total14400", "PRD example: 14,400 total units (about +24%)", cfg(conv(0.0407), {"total_units": 14400}, elig=690)),
        ("conv-mde10", "conversion 5%, MDE 10%", cfg(conv(0.05), {"mde": 0.10}, elig=2000)),
        ("conv-mde05-long", "conversion 2%, MDE 5%: exceeds 42 days", cfg(conv(0.02), {"mde": 0.05}, elig=800)),
        ("conv-mde25-fast", "conversion 20%, MDE 25%", cfg(conv(0.20), {"mde": 0.25}, elig=5000)),
        ("conv-cuped", "conversion 4%, MDE 10%, CUPED rho 0.5", cfg(conv(0.04), {"mde": 0.10}, rho=0.5, elig=1500)),
        ("conv-cuped-total", "conversion 4%, 20,000 units, CUPED rho 0.6", cfg(conv(0.04), {"total_units": 20000}, rho=0.6, elig=1500)),
        ("conv-w2080", "conversion 5%, 20/80 weights, MDE 15%", cfg(conv(0.05), {"mde": 0.15}, weights=(20, 80), elig=3000)),
        ("conv-w8020", "conversion 5%, 80/20 weights (control large), MDE 15%", cfg(conv(0.05), {"mde": 0.15}, weights=(80, 20), elig=3000)),
        ("conv-3arm", "conversion 5%, three arms, MDE 12%", cfg(conv(0.05), {"mde": 0.12}, weights=(1, 1, 1), elig=4000)),
        ("conv-3arm-total", "conversion 5%, three arms, 30,000 units", cfg(conv(0.05), {"total_units": 30000}, weights=(1, 1, 1), elig=4000)),
        ("conv-4arm-unequal", "conversion 8%, four arms 40/20/20/20, MDE 20%", cfg(conv(0.08), {"mde": 0.20}, weights=(40, 20, 20, 20), elig=6000)),
        ("conv-alpha10", "conversion 5%, alpha 0.10, power 0.9", cfg(conv(0.05), {"mde": 0.10}, alpha=0.10, power=0.9, elig=2500)),
        ("conv-total-small", "conversion 30%, 2,000 units: MDE has no root below p=1", cfg(conv(0.30), {"total_units": 2000}, elig=500)),
        ("conv-total-big", "conversion 10%, 400,000 units", cfg(conv(0.10), {"total_units": 400000}, elig=20000)),
        ("cont-mde05", "continuous mean 50, variance 900, MDE 5%", cfg(cont(50.0, 900.0), {"mde": 0.05}, elig=1200)),
        ("cont-cuped", "continuous mean 50, variance 900, MDE 5%, CUPED rho 0.7", cfg(cont(50.0, 900.0), {"mde": 0.05}, rho=0.7, elig=1200)),
        ("cont-cuped-total", "continuous, 10,000 units, CUPED rho 0.4", cfg(cont(20.0, 400.0), {"total_units": 10000}, rho=0.4, elig=900)),
        ("cont-reviewer", "reviewer's case: mean 10, variance 100, 2,000 total units, 1,000/day (MDE about 12.5%)", cfg(cont(10.0, 100.0), {"total_units": 2000}, elig=1000)),
        ("cont-w2080", "continuous, 20/80 weights", cfg(cont(100.0, 2500.0), {"mde": 0.03}, weights=(20, 80), elig=10000)),
        ("cont-3arm", "continuous, three arms", cfg(cont(75.0, 1600.0), {"mde": 0.04}, weights=(2, 1, 1), elig=8000)),
        ("cont-negative-mean", "continuous with negative mean (|mean| used)", cfg(cont(-30.0, 625.0), {"mde": 0.08}, elig=2000)),
        ("cont-long", "continuous, 600 eligible/day: over 42 days", cfg(cont(10.0, 400.0), {"mde": 0.02}, elig=600)),
        ("cont-exactly-6w", "continuous with a total near 42 days of traffic", cfg(cont(10.0, 100.0), {"total_units": 42000}, elig=1000)),
        ("cont-maxd-14", "continuous, 14-day cap", cfg(cont(10.0, 100.0), {"mde": 0.05}, elig=1000, maxd=14)),
        ("conv-short", "conversion 40%, MDE 30%: minimum one week", cfg(conv(0.40), {"mde": 0.30}, elig=100000)),
    ]
    cases = []
    for cid, desc, c in rows:
        cases.append({"id": "power-" + cid, "description": desc, "config": c, "expected": power_plan(c)})
    return cases


# --------------------------------------------------------------- multiple.json


def holm(p):
    m = len(p)
    order = sorted(range(m), key=lambda i: p[i])  # stable
    adj = [0.0] * m
    running = 0.0
    for rank, i in enumerate(order):
        running = max(running, min(1.0, (m - rank) * p[i]))
        adj[i] = running
    return adj


def build_multiple():
    rows = [
        ("single", [0.03]),
        ("single-one", [1.0]),
        ("two", [0.01, 0.04]),
        ("all-ones", [1.0, 1.0, 1.0, 1.0]),
        ("ties", [0.02, 0.02, 0.02, 0.5, 0.5]),
        ("ties-pair", [0.049, 0.049]),
        ("tiny", [1e-12, 1e-8, 3e-5, 0.0004]),
        ("with-zero", [0.0, 0.01, 0.2]),
        ("unsorted", [0.2, 0.001, 0.04, 0.03, 0.5, 0.0005]),
        ("sorted-asc", [0.001, 0.008, 0.039, 0.041, 0.042, 0.06, 0.074, 0.205, 0.212, 0.216]),
        ("descending", [0.9, 0.7, 0.5, 0.3, 0.1, 0.05]),
        ("holm-cap", [0.4, 0.5, 0.6]),
        ("bh-classic", [0.01, 0.013, 0.014, 0.19, 0.35, 0.5, 0.63, 0.67, 0.75, 0.81]),
        ("near-boundary", [0.05, 0.05, 0.05, 0.05, 0.05]),
    ]
    r = np.random.default_rng(7001)
    rows.append(("random-20", [float(v) for v in np.round(r.beta(0.4, 3.0, 20), 6)]))
    rows.append(("random-8-mixed", [float(v) for v in np.round(np.concatenate([r.beta(0.1, 20, 3), r.random(5)]), 6)]))
    cases = []
    for cid, p in rows:
        bh = [float(v) for v in sps.false_discovery_control(np.array(p), method="bh")]
        cases.append({"id": "multi-" + cid, "p_values": p, "expected": {"holm": holm(p), "bh": bh}})
    return cases


# ------------------------------------------------------------------------ main


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", required=True)
    args = ap.parse_args()
    out = args.out
    os.makedirs(out, exist_ok=True)

    ssrm_version = metadata.version("ssrm-test")
    gb = gb_oracle()
    ss = {"ssrm_test": ssrm_version}

    build_compare()
    cases = []
    for c in COMPARE:
        c = dict(c)
        c["expected"] = analyse(c)
        cases.append(c)
    write_file(out, "compare.json", meta(gb), cases)

    write_file(out, "sequential.json", meta(gb), build_sequential())

    chi, seqc = build_srm()
    # srm.json carries two named lists, not one "cases" list
    ids = [c["id"] for c in chi + seqc]
    assert len(ids) == len(set(ids))
    text = (
        '{"meta": ' + json.dumps(enc(meta({**gb, **ss})), allow_nan=False)
        + ',\n"chi2": [\n' + ",\n".join(json.dumps(enc(c), allow_nan=False) for c in chi)
        + '\n],\n"sequential": [\n' + ",\n".join(json.dumps(enc(c), allow_nan=False) for c in seqc)
        + "\n]}\n"
    )
    with open(os.path.join(out, "srm.json"), "w", encoding="utf-8", newline="\n") as fh:
        fh.write(text)
    print(f"srm.json: {len(chi)} chi2 + {len(seqc)} sequential cases, {len(text)} bytes")

    write_file(out, "power.json", meta({"scipy": "closed forms of ADR-0072 section 9"}), build_power())
    write_file(out, "multiple.json", meta({"holm": "reference implementation in generate.py", "bh": "scipy.stats.false_discovery_control"}), build_multiple())


if __name__ == "__main__":
    main()
