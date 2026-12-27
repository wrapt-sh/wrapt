//! Multiple-comparison corrections (ADR-0072 section 8).

use crate::types::InputError;

/// Validate the p-values and return the indices sorted ascending (stable).
fn sorted_order(p: &[f64]) -> Result<Vec<usize>, InputError> {
    if let Some(index) = p.iter().position(|v| !(0.0..=1.0).contains(v)) {
        return Err(InputError::InvalidPValue { index });
    }
    let mut order: Vec<usize> = (0..p.len()).collect();
    order.sort_by(|a, b| p[*a].total_cmp(&p[*b]));
    Ok(order)
}

/// Holm's step-down adjusted p-values, in input order. Controls the family-wise error rate.
///
/// # Errors
///
/// [`InputError::InvalidPValue`] for a NaN or a value outside [0, 1].
pub fn holm(p_values: &[f64]) -> Result<Vec<f64>, InputError> {
    let order = sorted_order(p_values)?;
    let m = p_values.len();
    let mut adjusted = vec![0.0; m];
    let mut running = 0.0_f64;
    for (rank, i) in order.into_iter().enumerate() {
        running = running.max(((m - rank) as f64 * p_values[i]).min(1.0));
        adjusted[i] = running;
    }
    Ok(adjusted)
}

/// Benjamini-Hochberg step-up q-values, in input order. Controls the false discovery rate; equal
/// to `scipy.stats.false_discovery_control(method="bh")`.
///
/// # Errors
///
/// [`InputError::InvalidPValue`] for a NaN or a value outside [0, 1].
pub fn benjamini_hochberg(p_values: &[f64]) -> Result<Vec<f64>, InputError> {
    let order = sorted_order(p_values)?;
    let m = p_values.len();
    let mut adjusted = vec![0.0; m];
    let mut running = 1.0_f64;
    for (rank, i) in order.into_iter().enumerate().rev() {
        running = running.min((m as f64 * p_values[i] / (rank + 1) as f64).min(1.0));
        adjusted[i] = running;
    }
    Ok(adjusted)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::float_cmp)]
mod tests {
    use super::*;

    fn close(a: &[f64], b: &[f64]) {
        assert_eq!(a.len(), b.len());
        for (x, y) in a.iter().zip(b) {
            assert!((x - y).abs() < 1e-12, "{a:?} vs {b:?}");
        }
    }

    #[test]
    fn holm_hand_example() {
        // sorted 0.01, 0.04, 0.03 -> 0.01*3, max(.03, 2*.03), max(.06, .04)
        close(&holm(&[0.01, 0.04, 0.03]).unwrap(), &[0.03, 0.06, 0.06]);
        close(&holm(&[0.4, 0.5, 0.6]).unwrap(), &[1.0, 1.0, 1.0]);
    }

    #[test]
    fn bh_hand_example() {
        // m=3: q = min over j>=i of 3 p / j
        close(
            &benjamini_hochberg(&[0.01, 0.04, 0.03]).unwrap(),
            &[0.03, 0.04, 0.04],
        );
    }

    #[test]
    fn ties_and_single_and_empty() {
        close(&holm(&[0.02, 0.02, 0.02]).unwrap(), &[0.06, 0.06, 0.06]);
        close(
            &benjamini_hochberg(&[0.02, 0.02, 0.02]).unwrap(),
            &[0.02, 0.02, 0.02],
        );
        assert_eq!(holm(&[0.03]).unwrap(), vec![0.03]);
        assert_eq!(benjamini_hochberg(&[1.0]).unwrap(), vec![1.0]);
        assert!(holm(&[]).unwrap().is_empty());
        assert!(benjamini_hochberg(&[]).unwrap().is_empty());
        close(&holm(&[0.0, 0.5]).unwrap(), &[0.0, 0.5]);
    }

    #[test]
    fn invalid_p_values() {
        for bad in [f64::NAN, -0.1, 1.1, f64::INFINITY] {
            assert_eq!(
                holm(&[0.5, bad]),
                Err(InputError::InvalidPValue { index: 1 })
            );
            assert_eq!(
                benjamini_hochberg(&[bad, 0.5]),
                Err(InputError::InvalidPValue { index: 0 })
            );
        }
    }
}
