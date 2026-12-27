//! Per-crate migrators run in a declared order (ADR-0003, plan D2, D4, D5).
//!
//! * [`MigratorSpec`]: one crate's sqlx [`Migrator`](sqlx::migrate::Migrator) plus its schema.
//! * [`MigrationOrder`]: the declared order, from `migrators.toml`.
//! * [`MigrationPlan`]: the registered specs, validated and put in order.
//! * [`run_all`]: bootstraps roles and schemas, then runs every migrator.
//! * [`check_versions`]: the startup check that the database matches the binary.

mod bootstrap;
mod check;
mod error;
mod order;
mod plan;
mod run;
mod spec;

use sqlx::PgConnection;

pub use bootstrap::{EXTENSIONS, bootstrap_sql_fingerprint};
pub use check::{VersionCheckError, VersionProblem, check_versions};
pub use error::MigrateError;
pub use order::{
    DEFAULT_MIGRATIONS, MigrationOrder, OrderEntry, OrderError, Privileges, RetiredSchema,
};
pub use plan::{MigrationPlan, PlanError, TEMPLATE_FORMAT, TEMPLATE_FORMAT_SQLX_VERSION};
pub use run::{MigrationReport, MigratorReport, RunOptions, run_all, run_all_with};
pub use spec::{MigratorSpec, SpecError};

/// Creates the roles and extensions a restore needs, and no schema (OV4f, plan D6 step 4): the
/// migrator and app roles, each schema role of `plan` with its membership of `harness_app`, the
/// plugin login roles, and the extensions. Run it on an emptied database before `pg_restore`; the
/// normal [`run_all`] afterwards finds the restored schemas and completes grants and migrations.
///
/// # Errors
/// [`MigrateError`] when a role or extension cannot be created.
pub async fn prepare_roles(
    conn: &mut PgConnection,
    plan: &MigrationPlan,
) -> Result<(), MigrateError> {
    bootstrap::prepare_roles(conn, plan).await
}
