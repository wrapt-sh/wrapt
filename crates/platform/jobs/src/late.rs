//! A jobs handle bound after the registry is built.

use std::sync::{Arc, OnceLock};

use crate::registry::{Jobs, WeakJobs};

/// A [`Jobs`] handle bound after the registry is built, for consumers, services and handlers
/// composed before it. Holds a [`WeakJobs`], so it never keeps the registry alive.
#[derive(Clone, Default)]
pub struct LateJobs(Arc<OnceLock<WeakJobs>>);

impl std::fmt::Debug for LateJobs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LateJobs")
            .field("bound", &self.0.get().is_some())
            .finish()
    }
}

impl LateJobs {
    /// An unbound handle.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds `jobs`; the first binding wins. Returns whether this call bound it.
    pub fn bind(&self, jobs: &Jobs) -> bool {
        self.0.set(jobs.downgrade()).is_ok()
    }

    /// The handle, once bound and while the registry lives.
    #[must_use]
    pub fn get(&self) -> Option<Jobs> {
        self.0.get()?.upgrade()
    }
}

#[cfg(test)]
mod tests {
    use wrapt_core::time::{ManualClock, Timestamp};

    use super::*;
    use crate::JobSpec;
    use crate::handler::{JobCtx, JobError, JobHandler};
    use futures_core::future::BoxFuture;
    use std::time::Duration;

    struct Noop;

    impl JobHandler for Noop {
        fn run<'a>(&'a self, _cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
            Box::pin(std::future::ready(Ok(())))
        }
    }

    fn jobs(kind: &'static str) -> Jobs {
        let start: Timestamp = "2026-10-20T13:06:11Z".parse().unwrap();
        Jobs::builder(Arc::new(ManualClock::new(start)))
            .job_kind(
                JobSpec {
                    kind,
                    queue: "default",
                    max_attempts: 3,
                    timeout: Duration::from_secs(30),
                    critical: false,
                },
                Arc::new(Noop),
            )
            .build()
            .unwrap()
    }

    #[test]
    fn get_is_none_before_bind() {
        let late = LateJobs::new();
        assert!(late.get().is_none());
        assert_eq!(format!("{late:?}"), "LateJobs { bound: false }");
    }

    #[test]
    fn the_first_binding_wins() {
        let late = LateJobs::new();
        let first = jobs("a.first");
        let second = jobs("a.second");
        assert!(late.bind(&first));
        assert!(!late.bind(&second));
        assert!(late.get().unwrap().kind("a.first").is_some());
        assert!(late.get().unwrap().kind("a.second").is_none());
        assert_eq!(format!("{late:?}"), "LateJobs { bound: true }");
    }

    #[test]
    fn get_is_none_after_every_jobs_clone_is_dropped() {
        let late = LateJobs::new();
        let j = jobs("a.first");
        let clone = j.clone();
        late.bind(&j);
        drop(j);
        assert!(late.get().is_some());
        drop(clone);
        assert!(late.get().is_none());
    }

    #[test]
    fn clones_share_the_binding() {
        let late = LateJobs::new();
        let copy = late.clone();
        let j = jobs("a.first");
        assert!(copy.bind(&j));
        assert!(late.get().is_some());
        assert!(!late.bind(&j));
    }
}
