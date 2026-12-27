//! The computed verdict (plan CM3a decision 11, ADR-0105): met or not from the measured value
//! against the target in the goal's direction, and how a closer's own `met` relates to it.

use wrapt_campaigns_api::Direction;

/// Why a verdict cannot be resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VerdictError {
    /// The closer's `met` differs from the computed one and no override reason was given
    /// (`campaigns.override_reason_required`).
    OverrideReasonRequired,
    /// The goal could not be measured and the closer gave no `met`.
    MetRequired,
}

/// Whether the measured `value` meets the `target`; equal is met. `None` when unmeasurable (no
/// value, or not a finite number).
pub(crate) fn computed_met(value: Option<f64>, target: f64, direction: Direction) -> Option<bool> {
    let v = value.filter(|v| v.is_finite())?;
    Some(match direction {
        Direction::Up => v >= target,
        Direction::Down => v <= target,
    })
}

/// The `met` to store and whether it overrides the computed one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Resolved {
    pub(crate) met: bool,
    /// The closer's `met` differs from the computed one (an override with a reason).
    pub(crate) overridden: bool,
}

/// Resolves the stored `met` from the computed one and the closer's input. Without a caller
/// value the computed one is used; a different caller value needs a non-blank reason; an
/// unmeasurable goal needs the caller's value.
pub(crate) fn resolve(
    computed: Option<bool>,
    caller: Option<bool>,
    override_reason: Option<&str>,
) -> Result<Resolved, VerdictError> {
    match (computed, caller) {
        (Some(c), None) => Ok(Resolved {
            met: c,
            overridden: false,
        }),
        (Some(c), Some(m)) if m == c => Ok(Resolved {
            met: m,
            overridden: false,
        }),
        (Some(_), Some(m)) => {
            if override_reason.is_some_and(|r| !r.trim().is_empty()) {
                Ok(Resolved {
                    met: m,
                    overridden: true,
                })
            } else {
                Err(VerdictError::OverrideReasonRequired)
            }
        }
        (None, Some(m)) => Ok(Resolved {
            met: m,
            overridden: false,
        }),
        (None, None) => Err(VerdictError::MetRequired),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case(Some(120.0), 100.0, Direction::Up, Some(true))]
    #[case(Some(100.0), 100.0, Direction::Up, Some(true))]
    #[case(Some(99.9), 100.0, Direction::Up, Some(false))]
    #[case(Some(80.0), 100.0, Direction::Down, Some(true))]
    #[case(Some(100.0), 100.0, Direction::Down, Some(true))]
    #[case(Some(100.1), 100.0, Direction::Down, Some(false))]
    #[case(Some(0.0), 0.0, Direction::Up, Some(true))]
    #[case(None, 100.0, Direction::Up, None)]
    #[case(Some(f64::NAN), 100.0, Direction::Up, None)]
    fn met_follows_target_and_direction(
        #[case] value: Option<f64>,
        #[case] target: f64,
        #[case] direction: Direction,
        #[case] expected: Option<bool>,
    ) {
        assert_eq!(computed_met(value, target, direction), expected);
    }

    #[test]
    fn computed_value_is_used_when_the_caller_omits_met() {
        let r = resolve(Some(true), None, None).unwrap();
        assert_eq!((r.met, r.overridden), (true, false));
        let r = resolve(Some(true), Some(true), None).unwrap();
        assert!(!r.overridden);
    }

    #[test]
    fn a_different_met_needs_a_reason() {
        assert_eq!(
            resolve(Some(true), Some(false), None),
            Err(VerdictError::OverrideReasonRequired)
        );
        assert_eq!(
            resolve(Some(true), Some(false), Some("  ")),
            Err(VerdictError::OverrideReasonRequired)
        );
        let r = resolve(Some(true), Some(false), Some("Launch slipped")).unwrap();
        assert_eq!((r.met, r.overridden), (false, true));
    }

    #[test]
    fn an_unmeasurable_goal_needs_the_callers_met() {
        assert_eq!(resolve(None, None, None), Err(VerdictError::MetRequired));
        let r = resolve(None, Some(false), None).unwrap();
        assert_eq!((r.met, r.overridden), (false, false));
    }
}
