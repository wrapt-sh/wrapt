//! Sessions and channels (rollups stopped by D6; plan DT3 D21, ADR-0061 §Session job, WEB-FR-22, WEB-FR-23).
//!
//! * [`job`]: `analytics.sessions` every five minutes and `analytics.sessions_nightly` once a
//!   night (D-1 rebuilt in each property's reporting time zone);
//! * [`channels`]: the default channel rule set, version 1;
//! * [`rebuild`]: one reporting day re-materialised on request (plan DT5 D7);
//! * [`rollups`]: the reporting-day range helper (the rollups themselves are no longer written).

pub mod channels;
pub(crate) mod goals;
pub mod job;
pub mod lock;
pub mod rebuild;
pub mod rollups;
pub(crate) mod sql;

pub use job::{
    NIGHTLY_KIND, SESSIONS_KIND, SessionsReport, run_sessions, run_sessions_nightly,
    run_sessions_nightly_with, run_sessions_with, sessions_job, sessions_job_with,
    sessions_nightly_job, sessions_nightly_job_with, sessions_nightly_schedule, sessions_schedule,
};
pub use lock::{
    LOCK_NAMESPACE, LOCK_RETRY, LOCK_WAIT, LeaseTiming, with_property_lock, with_property_lock_for,
    with_property_lock_hooked, with_property_lock_with,
};
pub use rebuild::session_rebuilder;
