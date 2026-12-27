//! Fixture crate `wrapt-fixture-gadgets`: a second migrating schema, `fx_gadgets`, for the
//! whole-path tests of ADR-0003 (migration order, role and schema isolation).

use wrapt_db::Schema;
use wrapt_db::migrate::MigratorSpec;

/// The schema this crate owns.
pub const SCHEMA: Schema = Schema::new("fx_gadgets");

/// The embedded migrations.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// The migrator as `wrapt-db` registers it.
#[must_use]
pub fn migrator_spec() -> MigratorSpec {
    MigratorSpec::new(SCHEMA, env!("CARGO_PKG_NAME"), &MIGRATOR)
}
