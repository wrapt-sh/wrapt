//! The error of [`run_all`](super::run_all).

fn version_text(version: Option<i64>) -> String {
    version.map_or_else(String::new, |v| format!(", migration {v}"))
}

/// Why [`run_all`](super::run_all) failed. Variants name the schema, the crate and, for a failed
/// migration, the version. Nothing here contains a database URL or a password.
#[derive(Debug, thiserror::Error)]
pub enum MigrateError {
    /// The run's own advisory lock could not be taken.
    #[error("could not take the migration advisory lock: {0}")]
    Lock(#[source] sqlx::Error),
    /// A role, schema or grant step of the bootstrap failed.
    #[error("bootstrap step `{step}` failed: {source}")]
    Bootstrap {
        /// What the step was doing.
        step: String,
        /// The database error.
        #[source]
        source: sqlx::Error,
    },
    /// The connected role cannot do something the bootstrap needs.
    #[error(
        "bootstrap needs the {privilege} privilege, which role `{role}` lacks; as a role that may grant it, run: {remedy}"
    )]
    MissingPrivilege {
        /// The missing privilege, such as `CREATE on database "harness"`.
        privilege: String,
        /// The role that was connected.
        role: String,
        /// The statement that grants it, such as `GRANT harness_migrator TO "ops" WITH SET TRUE`.
        remedy: String,
    },
    /// The schema exists but harness_migrator does not own it.
    #[error(
        "schema `{schema}` (crate `{crate_name}`) already exists and is owned by `{owner}`, not harness_migrator"
    )]
    ForeignSchema {
        /// The schema.
        schema: String,
        /// The crate that registered it.
        crate_name: String,
        /// Its current owner.
        owner: String,
    },
    /// A retired schema exists but harness_migrator does not own it, so it is not dropped.
    #[error(
        "retired schema `{schema}` exists and is owned by `{owner}`, not harness_migrator; the platform did not create it, so it is not dropped"
    )]
    ForeignRetiredSchema {
        /// The retired schema.
        schema: String,
        /// Its owner.
        owner: String,
    },
    /// Retiring a schema failed (a held lock on its tables fails here after 5 s).
    #[error("retired schema `{schema}`: {step} failed: {source}")]
    Retire {
        /// The retired schema.
        schema: String,
        /// What the step was doing.
        step: &'static str,
        /// The database error.
        #[source]
        source: sqlx::Error,
    },
    /// Creating or securing the history table failed.
    #[error("schema `{schema}` (crate `{crate_name}`): history table: {source}")]
    History {
        /// The schema.
        schema: String,
        /// The crate.
        crate_name: String,
        /// The database error.
        #[source]
        source: sqlx::Error,
    },
    /// A crate's migrator failed.
    #[error("schema `{schema}` (crate `{crate_name}`){}: {source}", version_text(*.version))]
    Migration {
        /// The schema.
        schema: String,
        /// The crate.
        crate_name: String,
        /// The version of the failed migration, when sqlx names one.
        version: Option<i64>,
        /// sqlx's error.
        #[source]
        source: sqlx::migrate::MigrateError,
    },
    /// The advisory lock stayed held by another session for the whole wait.
    #[error(
        "the migration advisory lock was still held after {waited:?} by backend pid(s) {holder_pids:?}"
    )]
    LockTimeout {
        /// How long the run waited.
        waited: std::time::Duration,
        /// Backend pids holding the lock (empty if it was released meanwhile).
        holder_pids: Vec<i32>,
    },
    /// A no-transaction migration left an invalid index (a failed `CREATE INDEX CONCURRENTLY`).
    #[error(
        "schema `{schema}` (crate `{crate_name}`), migration {version}: index `{index}` is invalid{}; drop it, fix the cause, then re-run (sqlx records nothing for a failed migration, so the re-run applies it again)",
        .cause.as_ref().map_or_else(String::new, |c| format!(" (the migration failed with: {c})"))
    )]
    InvalidIndex {
        /// The schema.
        schema: String,
        /// The crate.
        crate_name: String,
        /// The no-transaction migration that ran.
        version: i64,
        /// The invalid index.
        index: String,
        /// The migration's own error, when it failed.
        cause: Option<String>,
    },
    /// The schema already had an invalid index before a no-transaction migration was to run.
    #[error(
        "schema `{schema}` (crate `{crate_name}`) already has an invalid index `{index}`; drop it before migrating"
    )]
    InvalidIndexBeforeMigration {
        /// The schema.
        schema: String,
        /// The crate.
        crate_name: String,
        /// The invalid index.
        index: String,
    },
    /// Returning the connection to a clean state failed, so it must not be reused.
    #[error(
        "resetting the connection after the migration run failed ({source}); close this connection{}",
        .while_handling.as_ref().map_or_else(String::new, |e| format!(" (the run had already failed with: {e})"))
    )]
    Cleanup {
        /// The cleanup error.
        #[source]
        source: sqlx::Error,
        /// The error the run itself ended with, if any.
        while_handling: Option<String>,
    },
}
