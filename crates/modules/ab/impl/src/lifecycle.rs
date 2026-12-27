//! The lifecycle's transition table (plan D3, PRD-08 ABT-FR-02): which verbs a status admits.
//! Who may perform a verb is decided by the service (plan D4, D18).

use wrapt_ab_api::{AbError, ExperimentStatus};

/// A lifecycle verb.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verb {
    Submit,
    Approve,
    Reject,
    Start,
    Stop,
    Extend,
    Replan,
    #[allow(dead_code)]
    Decide,
    Archive,
}

impl Verb {
    /// The statuses the verb may be applied to.
    pub(crate) const fn from(self) -> &'static [ExperimentStatus] {
        use ExperimentStatus::{Decided, Draft, Review, Running, Stopped};
        match self {
            Self::Submit => &[Draft],
            Self::Approve | Self::Reject | Self::Start => &[Review],
            Self::Stop | Self::Extend | Self::Replan => &[Running],
            Self::Decide => &[Stopped],
            Self::Archive => &[Decided],
        }
    }

    /// `Ok` when the status admits the verb, otherwise the state conflict.
    pub(crate) fn admits(self, status: ExperimentStatus) -> Result<(), AbError> {
        if self.from().contains(&status) {
            Ok(())
        } else {
            Err(AbError::Conflict { existing: None })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ExperimentStatus::{Archived, Decided, Draft, Review, Running, Stopped};

    #[test]
    fn the_table_pins_the_prd() {
        assert!(Verb::Submit.admits(Draft).is_ok());
        assert!(Verb::Submit.admits(Review).is_err());
        for s in [Draft, Running, Stopped, Decided, Archived] {
            assert!(Verb::Approve.admits(s).is_err(), "{s}");
            assert!(Verb::Start.admits(s).is_err(), "{s}");
        }
        assert!(Verb::Start.admits(Review).is_ok());
        for v in [Verb::Stop, Verb::Extend, Verb::Replan] {
            assert!(v.admits(Running).is_ok());
            assert!(v.admits(Stopped).is_err());
        }
        assert!(Verb::Decide.admits(Stopped).is_ok());
        assert!(Verb::Archive.admits(Decided).is_ok());
        assert!(Verb::Archive.admits(Archived).is_err());
    }
}
