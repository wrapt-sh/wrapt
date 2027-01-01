//! The D4 transition relation and pure model of durable intents.

use wrapt_shell_api::ProposalState;

/// Every permitted state edge. Same-state bookkeeping is not a transition.
pub(crate) const fn allowed(from: ProposalState, to: ProposalState) -> bool {
    use ProposalState::*;
    matches!(
        (from, to),
        (
            Pending,
            // To failed only when nobody knows whether a policy's apply took effect.
            Approved | Rejected | Expired | Withdrawn | AutoApplied | Failed
        ) | (Approved, Applied | Failed)
            | (Failed, Applied)
            | (Applied | AutoApplied, Reverted)
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DecidedBy {
    User,
    Policy,
}

/// The shell intent differs from the module operation: retry uses the apply ledger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Intent {
    Apply,
    Retry,
    Revert,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Submission {
    Reviewable,
    Policy,
    Test,
}

/// Operation outcomes here include the safety proof from the caller: `Fallback` requires a
/// latest certain error or a definitive `NotApplied` settlement; unknown/fenced results never
/// imply a failure. SQL attempts and authorization are modeled by their accepted outcomes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Command {
    Approve,
    Reject,
    Withdraw,
    Expire,
    ApplyOk,
    ApplyCertainError,
    ApplyUnknown,
    ApplyFenced,
    Retry,
    Revert,
    RevertOk,
    RevertError,
    Fallback,
    SettleApplied,
    SettleReverted,
    SettleNotApplied,
    SettleUncertain,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Model {
    pub state: ProposalState,
    pub decided_by: Option<DecidedBy>,
    pub op: Option<Intent>,
    pub test: bool,
    /// The last operation ended without anybody knowing whether it took effect.
    pub unknown: bool,
}

impl Model {
    pub(crate) const fn submit(submission: Submission) -> Self {
        Self {
            state: ProposalState::Pending,
            decided_by: if matches!(submission, Submission::Policy) {
                Some(DecidedBy::Policy)
            } else {
                None
            },
            op: if matches!(submission, Submission::Policy) {
                Some(Intent::Apply)
            } else {
                None
            },
            test: matches!(submission, Submission::Test),
            unknown: false,
        }
    }

    /// Reject an invalid command without changing any part of the model.
    pub(crate) fn step(&mut self, command: Command) -> bool {
        use Command::*;
        use ProposalState::*;
        if self.test || matches!(self.state, Rejected | Expired | Withdrawn | Reverted) {
            return false;
        }
        let reviewable = self.state == Pending && self.decided_by.is_none() && self.op.is_none();
        let policy = self.state == Pending
            && self.decided_by == Some(DecidedBy::Policy)
            && self.op == Some(Intent::Apply);
        let applying = (self.state == Approved && self.op == Some(Intent::Apply))
            || (self.state == Failed && self.op == Some(Intent::Retry))
            || policy;
        let reverting =
            matches!(self.state, Applied | AutoApplied) && self.op == Some(Intent::Revert);
        match command {
            Approve if reviewable => {
                self.state = Approved;
                self.decided_by = Some(DecidedBy::User);
                self.op = Some(Intent::Apply);
            }
            Reject if reviewable => {
                self.state = Rejected;
                self.decided_by = Some(DecidedBy::User);
            }
            Withdraw if reviewable => self.state = Withdrawn,
            Expire if reviewable => self.state = Expired,
            ApplyOk | SettleApplied if applying => {
                self.state = if policy { AutoApplied } else { Applied };
                self.op = None;
            }
            ApplyCertainError if applying => {
                if policy {
                    self.decided_by = None;
                } else {
                    self.state = Failed;
                }
                self.op = None;
            }
            ApplyUnknown | ApplyFenced | SettleNotApplied if self.op.is_some() => {}
            SettleUncertain if applying || reverting => {
                if applying {
                    self.state = Failed;
                }
                self.op = None;
                self.unknown = true;
            }
            Retry if self.state == Failed && self.op.is_none() && !self.unknown => {
                self.op = Some(Intent::Retry);
            }
            Revert
                if matches!(self.state, Applied | AutoApplied)
                    && self.op.is_none()
                    && !self.unknown =>
            {
                self.op = Some(Intent::Revert);
            }
            RevertOk | SettleReverted if reverting => {
                self.state = Reverted;
                self.op = None;
            }
            RevertError if reverting => self.op = None,
            Fallback if policy => {
                self.decided_by = None;
                self.op = None;
            }
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use wrapt_shell_api::ProposalState::*;

    #[test]
    fn transitions_match_exactly_the_adr_table() {
        let edges = [
            (Pending, Approved),
            (Pending, Rejected),
            (Pending, Expired),
            (Pending, Withdrawn),
            (Pending, AutoApplied),
            (Pending, Failed),
            (Approved, Applied),
            (Approved, Failed),
            (Failed, Applied),
            (Applied, Reverted),
            (AutoApplied, Reverted),
        ];
        for &from in wrapt_shell_api::ProposalState::ALL {
            for &to in wrapt_shell_api::ProposalState::ALL {
                assert_eq!(
                    allowed(from, to),
                    edges.contains(&(from, to)),
                    "{from} -> {to}"
                );
            }
        }
    }

    #[test]
    fn transitions_model_recovers_apply_retry_revert_and_policy_fallback() {
        use Command::*;
        let mut m = Model::submit(Submission::Reviewable);
        assert!(m.step(Approve));
        assert_eq!(
            (m.state, m.decided_by, m.op),
            (Approved, Some(DecidedBy::User), Some(Intent::Apply))
        );
        assert!(m.step(ApplyUnknown));
        assert_eq!(m.state, Approved);
        assert!(m.step(SettleNotApplied));
        assert!(m.step(ApplyCertainError));
        assert_eq!((m.state, m.op), (Failed, None));
        assert!(m.step(Retry));
        assert!(m.step(ApplyCertainError));
        assert_eq!((m.state, m.op), (Failed, None));
        assert!(m.step(Retry));
        assert!(m.step(SettleApplied));
        assert_eq!(m.state, Applied);
        assert!(m.step(Revert));
        assert!(m.step(RevertError));
        assert_eq!((m.state, m.op), (Applied, None));
        assert!(m.step(Revert));
        assert!(m.step(SettleReverted));
        assert_eq!(m.state, Reverted);
        let mut p = Model::submit(Submission::Policy);
        for cmd in [Approve, Reject, Withdraw, Expire] {
            assert!(!p.step(cmd));
        }
        assert!(p.step(ApplyUnknown));
        assert_eq!(p.decided_by, Some(DecidedBy::Policy));
        assert!(p.step(Fallback));
        assert_eq!((p.state, p.decided_by, p.op), (Pending, None, None));
        assert!(p.step(Reject));
        assert_eq!(p.decided_by, Some(DecidedBy::User));
        let mut p = Model::submit(Submission::Policy);
        assert!(p.step(ApplyOk));
        assert_eq!(p.state, AutoApplied);
        assert!(p.step(Revert));
        assert!(p.step(SettleUncertain));
        assert_eq!((p.state, p.op), (AutoApplied, None));
        assert!(!p.step(Revert));
        let mut p = Model::submit(Submission::Policy);
        assert!(p.step(SettleUncertain));
        assert_eq!((p.state, p.op), (Failed, None));
        for cmd in [Approve, Reject, Retry, Fallback] {
            assert!(!p.step(cmd));
        }
    }

    proptest! {
        #[test]
        fn transitions_random_operations_preserve_all_invariants(
            submission in 0_u8..3,
            commands in prop::collection::vec(0_u8..17, 0..160),
        ) {
            let mut m = Model::submit(match submission { 0 => Submission::Reviewable, 1 => Submission::Policy, _ => Submission::Test });
            for command in commands {
                use Command::*;
                let cmd = [Approve, Reject, Withdraw, Expire, ApplyOk, ApplyCertainError, ApplyUnknown, Retry, Revert, RevertOk, RevertError, Fallback, SettleApplied, SettleReverted, SettleNotApplied, ApplyFenced, SettleUncertain][usize::from(command)];
                let before = m;
                let accepted = m.step(cmd);
                if before.unknown { prop_assert_eq!(m, before); }
                if before.state != m.state { prop_assert!(allowed(before.state, m.state)); }
                if !accepted { prop_assert_eq!(m, before); }
                if matches!(before.state, Rejected | Expired | Withdrawn | Reverted) { prop_assert_eq!(m, before); }
                if m.test { prop_assert_eq!(m.state, Pending); prop_assert_eq!(m.decided_by, None); prop_assert_eq!(m.op, None); }
                if before.decided_by != m.decided_by {
                    prop_assert!(matches!(cmd, Approve | Reject | Fallback | ApplyCertainError));
                }
                if before.decided_by == Some(DecidedBy::Policy) && matches!(cmd, Approve | Reject | Withdraw | Expire) { prop_assert!(!accepted); }
                if accepted && matches!(cmd, Approve | Reject) { prop_assert_eq!(m.decided_by, Some(DecidedBy::User)); }
                if accepted && matches!(cmd, Fallback) { prop_assert_eq!(m.decided_by, None); }
            }
        }
    }
}
