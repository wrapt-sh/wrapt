//! One error type for the transactional work, mapped to job and handler errors. Messages never
//! carry meeting content.

use wrapt_db::DbError;
use wrapt_events::EventsError;
use wrapt_graph::GraphError;
use wrapt_identity::IdentityError;
use wrapt_jobs::{JobError, JobsError};
use wrapt_meetings_api::MeetingsError;

#[derive(Debug)]
pub(crate) enum Failure {
    Sql(sqlx::Error),
    Db(DbError),
    Graph(GraphError),
    Events(EventsError),
    Jobs(JobsError),
    Identity(IdentityError),
    Meetings(MeetingsError),
    Invalid(&'static str),
    /// The purge fence is set: the work writes nothing and ends (PL5).
    Fenced,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Sql(e) => write!(f, "database: {e}"),
            Self::Db(e) => write!(f, "database: {e}"),
            Self::Graph(e) => write!(f, "graph: {e}"),
            Self::Events(e) => write!(f, "events: {e}"),
            Self::Jobs(e) => write!(f, "jobs: {e}"),
            Self::Identity(e) => write!(f, "identity: {e}"),
            Self::Meetings(e) => write!(f, "{e}"),
            Self::Invalid(why) => f.write_str(why),
            Self::Fenced => f.write_str("the meetings purge fence is set"),
        }
    }
}

macro_rules! from {
    ($($ty:ty => $variant:ident),+ $(,)?) => {$(
        impl From<$ty> for Failure {
            fn from(e: $ty) -> Self { Self::$variant(e) }
        }
    )+};
}
from!(
    sqlx::Error => Sql,
    DbError => Db,
    GraphError => Graph,
    EventsError => Events,
    JobsError => Jobs,
    IdentityError => Identity,
    MeetingsError => Meetings,
);

impl Failure {
    /// The job error of an unexpected failure: retried with backoff.
    pub(crate) fn job_error(&self) -> JobError {
        if matches!(self, Self::Fenced) {
            // A purge is running: the work ends without a write and without a retry.
            tracing::info!("meetings work stopped by the purge fence");
            return JobError::Cancelled;
        }
        tracing::warn!(error = %self, "meetings work failed");
        JobError::retryable("the meetings store is unavailable")
    }
}
