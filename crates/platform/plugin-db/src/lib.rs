//! The database interface through which a plugin reaches Wrapt's shared tables.
//!
//! A plugin that runs as a program of its own has a login of its own and no right on `graph`,
//! `events`, `audit` and `jobs`. It calls the functions of `wrapt_api_v1`, which find the plugin
//! by its login and let it read and change only what is its own or what its owner approved.
//!
//! Two schemas:
//!
//! * `wrapt_foundation_v1`: the tables that say which plugin may use what, and the functions that
//!   do the work. Each takes the plugin it acts for first. Only a role that owns the functions of
//!   a foundation may call them (the Directory: it writes inside the CRM's transactions, where
//!   the login is the CRM's).
//! * `wrapt_api_v1`: the same functions for the plugin that is logged in, and the views `my_*`.
//!   It only grows; a breaking change becomes `wrapt_api_v2`.
//!
//! The server's own crates (`wrapt-graph`, `wrapt-events`, `wrapt-jobs`) write through
//! `wrapt_api_v1` too, so there is one way to write these tables.

pub mod plugins;

use std::sync::LazyLock;

use sqlx::migrate::Migrator;
use wrapt_core::Ctx;
use wrapt_db::migrate::MigratorSpec;
use wrapt_db::{Db, DbError, Schema, Tx};

/// The rights of plugins and the functions behind the interface.
pub const FOUNDATION_SCHEMA: Schema = Schema::new("wrapt_foundation_v1");

/// The interface plugins call.
pub const API_SCHEMA: Schema = Schema::new("wrapt_api_v1");

/// The embedded `wrapt_foundation_v1` migrations.
pub static MIGRATOR: Migrator = sqlx::migrate!("./migrations");

/// The embedded `wrapt_api_v1` migrations. The macro takes the history table from this crate's
/// `sqlx.toml`, so this one is set by hand.
pub static API_MIGRATOR: LazyLock<Migrator> = LazyLock::new(|| {
    let mut migrator = sqlx::migrate!("./migrations-wrapt_api_v1");
    migrator.dangerous_set_table_name("wrapt_api_v1._sqlx_migrations");
    migrator
});

/// The modules that take no new files, because a purge has begun (`fence_set`).
///
/// # Errors
/// A database failure.
pub async fn fenced(db: &Db, cx: &Ctx) -> Result<Vec<String>, DbError> {
    let mut tx = Tx::begin(db, FOUNDATION_SCHEMA, cx).await?;
    let modules =
        sqlx::query_scalar("SELECT module FROM wrapt_foundation_v1.fence ORDER BY module")
            .fetch_all(&mut *tx)
            .await
            .map_err(DbError::from_sqlx)?;
    tx.commit().await?;
    Ok(modules)
}

/// Both migrators as `wrapt-db` registers them: the functions behind the interface first.
#[must_use]
pub fn migrator_specs() -> [MigratorSpec; 2] {
    [
        MigratorSpec::new(FOUNDATION_SCHEMA, env!("CARGO_PKG_NAME"), &MIGRATOR),
        MigratorSpec::new(
            API_SCHEMA,
            env!("CARGO_PKG_NAME"),
            LazyLock::force(&API_MIGRATOR),
        ),
    ]
}
