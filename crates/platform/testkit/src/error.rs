//! The test kit's error type.

/// Why a [`TestDb`](crate::TestDb) could not be set up. Never contains a database URL or password.
#[derive(Debug, thiserror::Error)]
pub enum TestKitError {
    /// Neither `WRAPT_TEST_DATABASE_URL` nor `WRAPT_PG_USER` is set.
    #[error(
        "no test database server is configured: set WRAPT_TEST_DATABASE_URL, or WRAPT_PG_USER and WRAPT_PG_PASSWORD \
         (in the environment or the workspace .env); see docs/dev-setup.md for how to start the local stack"
    )]
    NoServer,
    /// A setting has a value that cannot be used. The value is not shown.
    #[error("the setting {name} is not valid")]
    InvalidSetting {
        /// The setting's name.
        name: &'static str,
    },
    /// A database call failed.
    #[error("test database: {step}: {source}")]
    Database {
        /// What the kit was doing.
        step: String,
        /// The database error.
        #[source]
        source: sqlx::Error,
    },
    /// The migration plan could not be built (an invalid `migrators.toml`, an unreadable
    /// `migrations/` directory, a spec the order does not list).
    #[error("test database: migration plan: {0}")]
    Plan(String),
    /// Migrating the template database failed.
    #[error("test database: migrating the template: {0}")]
    Migrate(#[from] wrapt_db::migrate::MigrateError),
    /// Another process held the template build lock for too long.
    #[error("test database: gave up waiting for the template build lock after {seconds} s")]
    LockTimeout {
        /// How long the kit waited.
        seconds: u64,
    },
    /// An event publisher, consumer or consumer admin call failed.
    #[cfg(feature = "events")]
    #[error("events: {0}")]
    Events(#[from] wrapt_events::EventsError),
    /// A job queue call of the job helpers failed.
    #[cfg(feature = "jobs")]
    #[error("jobs: {0}")]
    Jobs(#[from] wrapt_jobs::JobsError),
    /// `drain` ran its round limit and work was still being produced (a consumer that always
    /// emits, or a job that keeps enqueueing itself).
    #[error("did not settle after {rounds} rounds: something keeps producing work")]
    NotSettled {
        /// The round limit that was reached.
        rounds: u32,
    },
    /// The command-line tool was given something it cannot use.
    #[error("{0}")]
    Usage(String),
}

impl TestKitError {
    /// A mapper that wraps an sqlx error with what the kit was doing (`.map_err(TestKitError::database("…"))`).
    pub fn database(step: impl Into<String>) -> impl FnOnce(sqlx::Error) -> Self {
        let step = step.into();
        move |source| Self::Database { step, source }
    }
}
