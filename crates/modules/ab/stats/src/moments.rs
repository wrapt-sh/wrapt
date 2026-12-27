//! Moments from sufficient statistics, with the unbiased (n − 1) denominators `gbstats` uses.

/// Mean from a sum; 0 for an empty sample.
pub(crate) fn mean(sum: f64, n: f64) -> f64 {
    if n == 0.0 { 0.0 } else { sum / n }
}

/// Unbiased variance from Σy and Σy²; 0 for `n <= 1`.
pub(crate) fn var(sum: f64, sum_sq: f64, n: f64) -> f64 {
    if n <= 1.0 {
        0.0
    } else {
        (sum_sq - sum * sum / n) / (n - 1.0)
    }
}

/// Unbiased covariance from Σa, Σb and Σab; 0 for `n <= 1`.
pub(crate) fn cov(sum_a: f64, sum_b: f64, sum_ab: f64, n: f64) -> f64 {
    if n <= 1.0 {
        0.0
    } else {
        (sum_ab - sum_a * sum_b / n) / (n - 1.0)
    }
}

/// `a ᵀ m b` for 4-vectors and a 4×4 matrix restricted to the rows `ri` and columns `ci`.
pub(crate) fn bilinear(
    a: &[f64],
    m: &[[f64; 4]; 4],
    rows: std::ops::Range<usize>,
    cols: std::ops::Range<usize>,
    b: &[f64],
) -> f64 {
    let mut total = 0.0;
    for (i, r) in rows.enumerate() {
        for (j, c) in cols.clone().enumerate() {
            total += a[i] * m[r][c] * b[j];
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unbiased_moments() {
        // y = [1, 2, 3, 4]: sum 10, sum_sq 30, var 5/3
        assert!((mean(10.0, 4.0) - 2.5).abs() < 1e-15);
        assert!((var(10.0, 30.0, 4.0) - 5.0 / 3.0).abs() < 1e-12);
        // x = y: cov equals var
        assert!((cov(10.0, 10.0, 30.0, 4.0) - 5.0 / 3.0).abs() < 1e-12);
    }

    #[test]
    fn degenerate_samples_give_zero() {
        assert!(mean(5.0, 0.0).abs() < f64::EPSILON);
        assert!(var(5.0, 25.0, 1.0).abs() < f64::EPSILON);
        assert!(cov(5.0, 5.0, 25.0, 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn bilinear_form() {
        let mut m = [[0.0; 4]; 4];
        m[0][0] = 2.0;
        m[1][1] = 3.0;
        m[2][0] = 5.0;
        let v = bilinear(&[1.0, 1.0], &m, 0..2, 0..2, &[1.0, 2.0]);
        assert!((v - (2.0 + 6.0)).abs() < 1e-15);
        let w = bilinear(&[1.0, 1.0], &m, 2..4, 0..2, &[1.0, 2.0]);
        assert!((w - 5.0).abs() < 1e-15);
    }
}
