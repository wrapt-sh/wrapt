//! The deploy step (plan D10): `wrapt-server migrate`.
//!
//! [`run`] opens one dedicated connection with the migrator credentials, runs
//! `wrapt_db::migrate::run_all` with the declared plan, issues the platform-role grants below
//! and reconciles the jobs definitions with `Jobs::sync`.
//!
//! A module role gets `wrapt-events`' `grants.toml` privileges from a generated migration, but
//! `wrapt-identity`'s migrator runs first in `migrators.toml` (the graph's foreign keys need its
//! users), before the `audit` schema exists, and `arch-check` forbids grants in platform
//! migrations. So the deploy step issues them after `run_all`, as `harness_migrator` (the owner of
//! both schemas), derived from [`wrapt_events::grants::required_grants`], never hand-written.
//! `GRANT` is idempotent, so every run reissues them.

use sha2::{Digest, Sha256};
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use wrapt_clickhouse::migrate::{
    self as ch_migrate, LockError, MigrateError as ChMigrateError, MigrationGuard, MigrationLock,
    RunReport, SchemaState,
};
use wrapt_core::Ctx;
use wrapt_db::Schema;
use wrapt_db::migrate::{MigrationReport, run_all};
use wrapt_events::grants::{GrantKind, required_grants};
use wrapt_jobs::{Generation, JobsError, SyncReport};

use crate::App;

/// Why the deploy step failed. Messages never carry a connection URL.
#[derive(Debug, thiserror::Error)]
pub enum MigrateError {
    /// The migrator connection could not be opened.
    #[error("cannot connect with the migrator credentials: {0}")]
    Connect(sqlx::Error),
    /// A migrator failed.
    #[error("migration failed: {0}")]
    Migrate(#[from] wrapt_db::migrate::MigrateError),
    /// A platform grant could not be issued.
    #[error("cannot grant the platform roles their privileges: {0}")]
    Grants(sqlx::Error),
    /// The ClickHouse step failed (unreachable, a modified or newer ledger, a failing statement,
    /// the lock). The text names the URL, never the password.
    #[error("{0}")]
    ClickHouse(String),
    /// The jobs definitions could not be reconciled (`StaleGeneration` for an older generation).
    #[error("cannot reconcile the jobs definitions: {0}")]
    Jobs(#[from] JobsError),
}

/// What [`run`] did.
#[derive(Debug, Clone)]
pub struct MigrateReport {
    /// What each migrator applied.
    pub migration: MigrationReport,
    /// What the jobs reconciliation changed.
    pub sync: SyncReport,
    /// The generation passed to `Jobs::sync`.
    pub generation: u64,
    /// What the ClickHouse step did.
    pub clickhouse: ClickHouseReport,
}

/// What one ClickHouse schema's migration did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClickHouseSchemaReport {
    /// The schema's owner (`analytics`).
    pub owner: &'static str,
    /// Versions applied by this run.
    pub applied: Vec<u64>,
    /// Versions that were already applied.
    pub skipped: Vec<u64>,
}

/// The ClickHouse step of `wrapt-server migrate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClickHouseReport {
    /// `[clickhouse]` resolves to no URL: the step is skipped and the command succeeds.
    NotConfigured,
    /// Each registered schema, in registration order.
    Migrated(Vec<ClickHouseSchemaReport>),
}

impl ClickHouseReport {
    /// The schemas that were migrated; `None` when ClickHouse is not configured.
    #[must_use]
    pub fn schemas(&self) -> Option<&[ClickHouseSchemaReport]> {
        match self {
            Self::NotConfigured => None,
            Self::Migrated(schemas) => Some(schemas),
        }
    }
}

impl MigrateReport {
    /// The lines `wrapt-server migrate` prints for the ClickHouse step:
    /// `clickhouse: not configured, skipped`, or one
    /// `clickhouse <owner>: applied [..], skipped [..]` line per schema.
    #[must_use]
    pub fn clickhouse_lines(&self) -> Vec<String> {
        match &self.clickhouse {
            ClickHouseReport::NotConfigured => {
                vec!["clickhouse: not configured, skipped".to_owned()]
            }
            ClickHouseReport::Migrated(schemas) => schemas
                .iter()
                .map(|s| {
                    format!(
                        "clickhouse {}: applied {:?}, skipped {:?}",
                        s.owner, s.applied, s.skipped
                    )
                })
                .collect(),
        }
    }
}

/// The key of the Postgres advisory lock that serializes ClickHouse migrations: the
/// first eight bytes of the SHA-256 of `"harness-clickhouse-migrate"`, big endian, as an `i64`.
/// The lock is taken in the application database on the migrate command's own connection.
#[must_use]
pub fn clickhouse_lock_key() -> i64 {
    let digest = Sha256::digest(b"harness-clickhouse-migrate");
    let mut bytes = [0_u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    i64::from_be_bytes(bytes)
}

/// A [`MigrationLock`] over a session-level Postgres advisory lock on a connection the migrate
/// command owns. The lock is reentrant within the session, so one schema after another can take
/// it; [`PgAdvisoryLock::release`] unlocks on the same session, and closing the connection
/// releases it as well.
struct PgAdvisoryLock<'a> {
    conn: tokio::sync::Mutex<&'a mut PgConnection>,
}

#[async_trait::async_trait]
impl MigrationLock for PgAdvisoryLock<'_> {
    async fn acquire(&self) -> Result<MigrationGuard, LockError> {
        let mut conn = self.conn.lock().await;
        sqlx::query("SELECT pg_advisory_lock($1)")
            .bind(clickhouse_lock_key())
            .execute(&mut **conn)
            .await
            .map_err(|e| LockError(e.to_string()))?;
        // Released by `PgAdvisoryLock::release` (same session) or when the connection closes.
        Ok(MigrationGuard::new(()))
    }
}

impl PgAdvisoryLock<'_> {
    async fn release(&self) {
        let mut conn = self.conn.lock().await;
        // Best effort: closing the session releases it anyway.
        let _ = sqlx::query("SELECT pg_advisory_unlock_all()")
            .execute(&mut **conn)
            .await;
    }
}

/// What to do with a ClickHouse store that a newer release migrated.
#[derive(Clone, Copy, PartialEq, Eq)]
enum NewerStore {
    /// `wrapt-server migrate`: the operator runs the wrong binary.
    Refuse,
    /// The start of a server that migrates itself. Somebody whose upgrade failed restored the
    /// Postgres dump and starts the older version again. The dump does not hold the store, and an
    /// older server can work with a newer one (ADR-0003), as the check that follows says too.
    Accept,
}

/// Migrates the database, grants the platform roles, and syncs the jobs definitions.
///
/// The generation is `generation`, else `[release] generation`, else the clock's now in Unix
/// seconds (plan D10).
///
/// # Errors
/// [`MigrateError`].
pub async fn run(app: &App, generation: Option<u64>) -> Result<MigrateReport, MigrateError> {
    run_with(app, generation, NewerStore::Refuse).await
}

/// [`run`] for a server that migrates itself when it starts (`[server] auto_migrate`): a ClickHouse
/// store that has everything this binary needs, and more from a newer release, is left as it is.
/// A newer Postgres database is refused, as always.
///
/// # Errors
/// [`MigrateError`].
pub async fn run_at_start(app: &App) -> Result<MigrateReport, MigrateError> {
    run_with(app, None, NewerStore::Accept).await
}

async fn run_with(
    app: &App,
    generation: Option<u64>,
    newer: NewerStore,
) -> Result<MigrateReport, MigrateError> {
    let mut conn = PgConnection::connect_with(app.migrator_options())
        .await
        .map_err(MigrateError::Connect)?;
    let migrated = migrate_and_grant(&mut conn, app).await;
    // The ClickHouse step runs on the same connection, which holds its advisory lock.
    let clickhouse = match &migrated {
        Ok(_) => migrate_clickhouse(&mut conn, app, newer).await,
        Err(_) => Ok(ClickHouseReport::NotConfigured),
    };
    // Best effort: the connection is done either way.
    let _ = conn.close().await;
    let migration = migrated?;
    let clickhouse = clickhouse?;

    let platform = &app.platform;
    let generation = generation
        .or(platform.release.generation)
        .unwrap_or_else(|| {
            u64::try_from(platform.clock.now().as_jiff().as_second()).unwrap_or_default()
        });
    let cx = Ctx::system("migrate", platform.clock.clone());
    let sync = app
        .jobs
        .sync(&platform.db, &cx, Generation(generation))
        .await?;
    Ok(MigrateReport {
        migration,
        sync,
        generation,
        clickhouse,
    })
}

/// Runs every registered ClickHouse schema, in registration order, under the advisory lock.
async fn migrate_clickhouse(
    conn: &mut PgConnection,
    app: &App,
    newer: NewerStore,
) -> Result<ClickHouseReport, MigrateError> {
    let Some(ch) = &app.platform.clickhouse else {
        return Ok(ClickHouseReport::NotConfigured);
    };
    let lock = PgAdvisoryLock {
        conn: tokio::sync::Mutex::new(conn),
    };
    let mut schemas = Vec::new();
    let mut failure = None;
    for spec in &app.clickhouse_schemas {
        let mut result = ch_migrate::run(ch, spec, ch.databases(), &lock).await;
        if newer == NewerStore::Accept
            && matches!(result, Err(ChMigrateError::Unknown { .. }))
            && let Ok(SchemaState::Current { newer }) =
                ch_migrate::check(ch, spec, ch.databases()).await
        {
            tracing::warn!(
                owner = spec.owner,
                ?newer,
                "a newer release migrated the ClickHouse store; it is left as it is"
            );
            result = Ok(RunReport {
                applied: Vec::new(),
                skipped: spec.migrations.iter().map(|m| m.version).collect(),
            });
        }
        match result {
            Ok(report) => schemas.push(ClickHouseSchemaReport {
                owner: spec.owner,
                applied: report.applied,
                skipped: report.skipped,
            }),
            Err(error) => {
                failure = Some(clickhouse_failure(ch.url(), spec.owner, &error));
                break;
            }
        }
    }
    lock.release().await;
    match failure {
        Some(error) => Err(error),
        None => Ok(ClickHouseReport::Migrated(schemas)),
    }
}

fn clickhouse_failure(url: &str, owner: &str, error: &ChMigrateError) -> MigrateError {
    let unreachable = matches!(error, ChMigrateError::ClickHouse(e) if e.is_unreachable());
    let fix = if unreachable {
        "start the analytics profile (docker compose --profile analytics up -d), or unset \
         WRAPT_CH_PASSWORD to run without ClickHouse"
    } else {
        "fix the ClickHouse schema or point [clickhouse] at the right server; unset \
         WRAPT_CH_PASSWORD to run without ClickHouse"
    };
    MigrateError::ClickHouse(format!(
        "ClickHouse migration of `{owner}` failed at {url}: {error}; {fix}"
    ))
}

async fn migrate_and_grant(
    conn: &mut PgConnection,
    app: &App,
) -> Result<MigrationReport, MigrateError> {
    let migration = run_all(conn, &app.plan).await?;
    grant_platform_roles(conn)
        .await
        .map_err(MigrateError::Grants)?;
    Ok(migration)
}

/// Issues [`platform_grant_statements`] as `harness_migrator`, the owner of the schemas.
async fn grant_platform_roles(conn: &mut PgConnection) -> Result<(), sqlx::Error> {
    sqlx::raw_sql("SET ROLE harness_migrator")
        .execute(&mut *conn)
        .await?;
    let mut result = Ok(());
    for statement in platform_grant_statements() {
        if let Err(error) = sqlx::raw_sql(AssertSqlSafe(statement))
            .execute(&mut *conn)
            .await
        {
            result = Err(error);
            break;
        }
    }
    let reset = sqlx::raw_sql("RESET ROLE").execute(&mut *conn).await;
    result?;
    reset.map(|_| ())
}

/// A platform role that writes through another platform crate in its own transaction, and the
/// crate whose derived grants it receives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlatformGrant {
    /// The schema whose role receives the grants.
    pub role_schema: Schema,
    /// The platform crate whose `grants.toml` is applied.
    pub from: PlatformCrate,
}

/// The platform crates whose grants another platform role may need.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlatformCrate {
    /// `wrapt-events`: the outbox and the audit trail.
    Events,
}

/// Every platform role that gets another platform crate's derived grants. Today:
/// identity, settings, projects, plugins, events and jobs write the security audit through `wrapt-events`.
///
/// Relocation has a migration for its own, as a module has. It is here too because a server that a
/// cancelled move empties keeps the schema `relocation`: that migration does not run again, while
/// the schemas it gives rights on are new.
pub const PLATFORM_GRANTS: &[PlatformGrant] = &[
    PlatformGrant {
        role_schema: wrapt_identity::SCHEMA,
        from: PlatformCrate::Events,
    },
    PlatformGrant {
        role_schema: wrapt_settings::SCHEMA,
        from: PlatformCrate::Events,
    },
    PlatformGrant {
        role_schema: wrapt_projects::SCHEMA,
        from: PlatformCrate::Events,
    },
    PlatformGrant {
        role_schema: wrapt_plugins::SCHEMA,
        from: PlatformCrate::Events,
    },
    PlatformGrant {
        role_schema: wrapt_events::SCHEMA,
        from: PlatformCrate::Events,
    },
    PlatformGrant {
        role_schema: wrapt_jobs::SCHEMA,
        from: PlatformCrate::Events,
    },
    PlatformGrant {
        role_schema: wrapt_relocation::SCHEMA,
        from: PlatformCrate::Events,
    },
];

/// The `GRANT` statements of [`PLATFORM_GRANTS`], in a stable order, each one statement. They are
/// built from the crates' `grants.toml`, as `cargo xtask new-grants` would generate them.
#[must_use]
pub fn platform_grant_statements() -> Vec<String> {
    let mut statements = Vec::new();
    for entry in PLATFORM_GRANTS {
        let role = entry.role_schema.role();
        let grants = match entry.from {
            PlatformCrate::Events => required_grants(),
        };
        for grant in grants {
            let privileges = grant.privileges.join(", ");
            statements.push(match grant.kind {
                GrantKind::Schema => {
                    format!("GRANT {privileges} ON SCHEMA {} TO {role}", grant.name)
                }
                GrantKind::Table => format!("GRANT {privileges} ON {} TO {role}", grant.name),
            });
        }
    }
    statements
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_writers_get_exactly_the_derived_events_grants() {
        assert_eq!(
            platform_grant_statements(),
            [
                "GRANT USAGE ON SCHEMA events TO harness_identity",
                "GRANT USAGE ON SCHEMA audit TO harness_identity",
                "GRANT INSERT ON events.outbox TO harness_identity",
                "GRANT INSERT ON audit.entry TO harness_identity",
                "GRANT USAGE ON SCHEMA events TO harness_settings",
                "GRANT USAGE ON SCHEMA audit TO harness_settings",
                "GRANT INSERT ON events.outbox TO harness_settings",
                "GRANT INSERT ON audit.entry TO harness_settings",
                "GRANT USAGE ON SCHEMA events TO harness_projects",
                "GRANT USAGE ON SCHEMA audit TO harness_projects",
                "GRANT INSERT ON events.outbox TO harness_projects",
                "GRANT INSERT ON audit.entry TO harness_projects",
                "GRANT USAGE ON SCHEMA events TO harness_plugins",
                "GRANT USAGE ON SCHEMA audit TO harness_plugins",
                "GRANT INSERT ON events.outbox TO harness_plugins",
                "GRANT INSERT ON audit.entry TO harness_plugins",
                "GRANT USAGE ON SCHEMA events TO harness_events",
                "GRANT USAGE ON SCHEMA audit TO harness_events",
                "GRANT INSERT ON events.outbox TO harness_events",
                "GRANT INSERT ON audit.entry TO harness_events",
                "GRANT USAGE ON SCHEMA events TO harness_jobs",
                "GRANT USAGE ON SCHEMA audit TO harness_jobs",
                "GRANT INSERT ON events.outbox TO harness_jobs",
                "GRANT INSERT ON audit.entry TO harness_jobs",
                "GRANT USAGE ON SCHEMA events TO harness_relocation",
                "GRANT USAGE ON SCHEMA audit TO harness_relocation",
                "GRANT INSERT ON events.outbox TO harness_relocation",
                "GRANT INSERT ON audit.entry TO harness_relocation",
            ]
        );
    }
}
