//! [`run_all`] (ADR-0003, plan D4, D5, section 5.2).

use std::time::Duration;

use sqlx::migrate::{Migrate, MigrateError as SqlxMigrateError};
use sqlx::{AssertSqlSafe, Connection, PgConnection, query_as, query_scalar, raw_sql};

use super::bootstrap::{adopt_partitions, backoff, bootstrap, ident, retire, sql};
use super::error::MigrateError;
use super::plan::MigrationPlan;
use super::spec::MigratorSpec;
use tokio::time::Instant;

/// The two keys of the advisory lock `run_all` holds for a whole run. The two-key form lives in a
/// different lock space from sqlx's single-key migrator lock, so the two cannot collide.
const LOCK_KEY_1: i32 = 0x4841_5253; // "HARS"
const LOCK_KEY_2: i32 = 0x4d49_4752; // "MIGR"

/// Holders of the run's advisory lock (database-local, two-key form, granted).
const LOCK_HOLDERS: &str = "SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND granted \
    AND objsubid = 2 AND classid = $1::int4::oid AND objid = $2::int4::oid \
    AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
    ORDER BY pid";

/// Invalid indexes (a failed `CREATE INDEX CONCURRENTLY` leaves one) in one schema.
const INVALID_INDEXES: &str = "SELECT c.relname::text FROM pg_index i \
    JOIN pg_class c ON c.oid = i.indexrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
    WHERE n.nspname = $1 AND NOT i.indisvalid ORDER BY 1";

/// How [`run_all_with`] behaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunOptions {
    /// How long to wait for the run's advisory lock before failing with
    /// [`MigrateError::LockTimeout`]. Default: 10 minutes.
    pub lock_wait: Duration,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            lock_wait: Duration::from_secs(600),
        }
    }
}

/// What one migrator did in a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigratorReport {
    /// The schema.
    pub schema: String,
    /// The crate.
    pub crate_name: String,
    /// Versions this run applied, ascending.
    pub applied: Vec<i64>,
}

/// What [`run_all`] did, one entry per migrator in plan order.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MigrationReport {
    /// Per-migrator results in the order they ran.
    pub migrators: Vec<MigratorReport>,
    /// Retired schemas this run dropped (a retired schema that no longer exists is not listed).
    pub retired: Vec<String>,
    /// Partitions the connecting role owned that this run handed to `harness_migrator`, as
    /// `schema.name` (ADR-0003, "Partitions created at runtime").
    pub adopted: Vec<String>,
}

/// Bootstraps roles and schemas, then runs every migrator of `plan` in order.
///
/// 1. Takes a two-key session advisory lock (polling `pg_try_advisory_lock`), held for the whole
///    run, so concurrent runs on one database go one after the other.
/// 2. Creates what is missing: `harness_migrator` (`NOLOGIN CREATEROLE`), `harness_app` and
///    `harness_<schema>` (`NOLOGIN`), each schema owned by `harness_migrator`, usage and default
///    privileges for the schema role, and `harness_<schema>` granted to `harness_app` with
///    `INHERIT FALSE, SET TRUE`. Then hands to `harness_migrator` the partitions of the live
///    schemas that the connecting role created at runtime, with the schema role's default table
///    privileges (ADR-0003).
/// 3. Sets `lock_timeout` to 5 s and switches to `harness_migrator`. Retires the plan's retired
///    schemas (drops each one that exists and revokes its role's privileges; ADR-0003). Phase one, per migrator in
///    plan order: creates the history table and revokes writes on it from the schema role in one
///    transaction, reads and validates the applied history and works out what is pending
///    (nothing is applied until every migrator's history has passed). Phase two applies the
///    pending migrations, migrator by migrator.
/// 4. On every exit path releases all advisory locks and resets the role and the timeouts.
///
/// `conn` must be a dedicated connection: step 4 releases every session advisory lock on it and
/// returns the role and timeouts to their defaults (it does not restore caller-set values). If
/// that cleanup itself fails the error says to close the connection. Migrators before a failed
/// one stay committed; later ones do not run.
///
/// # Errors
/// [`MigrateError`], naming the schema, the crate and, for a failed migration, the version.
pub async fn run_all(
    conn: &mut PgConnection,
    plan: &MigrationPlan,
) -> Result<MigrationReport, MigrateError> {
    run_all_with(conn, plan, RunOptions::default()).await
}

/// [`run_all`] with explicit [`RunOptions`].
///
/// Migrations are applied one at a time in ascending version order, and before each one the
/// session returns to the baseline (`lock_timeout` 5 s, server-default `statement_timeout`), so
/// a `SET` in one file never reaches the next. Before a no-transaction migration the migrator's
/// schema must hold no invalid index ([`MigrateError::InvalidIndexBeforeMigration`]); after one
/// that failed, an invalid index it left (a failed `CREATE INDEX CONCURRENTLY`) is reported as
/// [`MigrateError::InvalidIndex`].
///
/// # Errors
/// As for [`run_all`], plus [`MigrateError::LockTimeout`], [`MigrateError::InvalidIndex`] and
/// [`MigrateError::InvalidIndexBeforeMigration`].
pub async fn run_all_with(
    conn: &mut PgConnection,
    plan: &MigrationPlan,
    opts: RunOptions,
) -> Result<MigrationReport, MigrateError> {
    let result = run_locked(conn, plan, opts).await;
    let cleanup = raw_sql(sql::CLEANUP).execute(&mut *conn).await;
    match (result, cleanup) {
        (result, Ok(_)) => result,
        (result, Err(source)) => Err(MigrateError::Cleanup {
            source,
            while_handling: result.err().map(|e| e.to_string()),
        }),
    }
}

async fn run_locked(
    conn: &mut PgConnection,
    plan: &MigrationPlan,
    opts: RunOptions,
) -> Result<MigrationReport, MigrateError> {
    let started = Instant::now();
    // Poll with `pg_try_advisory_lock` instead of blocking in `pg_advisory_lock`: a blocked
    // statement holds a virtual transaction, and the lock holder's `CREATE INDEX CONCURRENTLY`
    // waits for every such transaction, which deadlocks (PostgreSQL then aborts the waiter).
    let mut attempt = 0;
    let mut last_warn: Option<Instant> = None;
    loop {
        let acquired: bool = query_scalar(sql::TRY_LOCK)
            .bind(LOCK_KEY_1)
            .bind(LOCK_KEY_2)
            .fetch_one(&mut *conn)
            .await
            .map_err(MigrateError::Lock)?;
        if acquired {
            break;
        }
        let waited = started.elapsed();
        if waited >= opts.lock_wait {
            let holder_pids = query_scalar(LOCK_HOLDERS)
                .bind(LOCK_KEY_1)
                .bind(LOCK_KEY_2)
                .fetch_all(&mut *conn)
                .await
                .unwrap_or_default();
            return Err(MigrateError::LockTimeout {
                waited,
                holder_pids,
            });
        }
        if last_warn.is_none_or(|t: Instant| t.elapsed() >= Duration::from_secs(5)) {
            tracing::warn!(
                waited_ms = u64::try_from(waited.as_millis()).unwrap_or(u64::MAX),
                "migration advisory lock is held by another session; waiting"
            );
            last_warn = Some(Instant::now());
        }
        attempt = (attempt + 1).min(4);
        backoff(attempt).await;
    }

    // Bootstrap and the history-table steps wait at most 5 s for a lock, like the migrations.
    raw_sql(sql::SET_LOCK_TIMEOUT)
        .execute(&mut *conn)
        .await
        .map_err(|source| MigrateError::Bootstrap {
            step: sql::SET_LOCK_TIMEOUT.to_owned(),
            source,
        })?;
    bootstrap(conn, plan).await?;
    // As the connecting role, which owns what it created at runtime through a DDL pool.
    let adopted = adopt_partitions(conn, plan).await?;

    for statement in [sql::SET_ROLE] {
        raw_sql(statement)
            .execute(&mut *conn)
            .await
            .map_err(|source| MigrateError::Bootstrap {
                step: statement.to_owned(),
                source,
            })?;
    }

    // Retire schemas whose crate was removed, before any history is validated.
    let retired = retire(conn, plan).await?;
    if !retired.is_empty() {
        tracing::info!(schemas = ?retired, "retired schemas dropped");
    }

    // Phase 1: look at every crate's history before applying anything (ADR-0003), so a broken
    // history in a later crate stops the run before an earlier crate's pending migrations land.
    let mut prepared = Vec::with_capacity(plan.specs().len());
    for spec in plan.specs() {
        prepared.push(prepare(conn, spec).await?);
    }

    // Phase 2: apply, crate by crate in plan order.
    let mut report = MigrationReport {
        retired,
        adopted,
        ..MigrationReport::default()
    };
    for (spec, pending) in plan.specs().iter().zip(prepared) {
        report.migrators.push(apply(conn, spec, pending).await?);
    }
    tracing::info!(
        migrators = report.migrators.len(),
        elapsed_ms = elapsed_ms(started),
        "migrations finished"
    );
    Ok(report)
}

/// `(version, no_tx)` of the migrations still to apply, ascending.
type Pending = Vec<(i64, bool)>;

/// Secures the history table, reads and validates the applied history and works out what is
/// pending. Applies nothing. When a no-transaction migration is pending, also checks that the
/// schema holds no invalid index.
async fn prepare(conn: &mut PgConnection, spec: &MigratorSpec) -> Result<Pending, MigrateError> {
    let schema = spec.schema().name();
    let crate_name = spec.crate_name();
    let table = spec.migrator().table_name.to_string();
    let history = |source| MigrateError::History {
        schema: schema.to_owned(),
        crate_name: crate_name.to_owned(),
        source,
    };

    secure_history_table(conn, spec, &table)
        .await
        .map_err(history)?;
    let rows = applied_rows(conn, &table).await.map_err(history)?;
    let migrator = spec.migrator();
    // Validate the whole applied history now, whether or not anything is pending (sqlx's own
    // `Migrator::run` does the same). Deliberately stricter than `check_versions`: the migrate
    // step runs from the binary that must know every version already applied.
    if let Some(source) = validate_applied(migrator, &rows) {
        return Err(MigrateError::Migration {
            schema: schema.to_owned(),
            crate_name: crate_name.to_owned(),
            version: failed_version(&source),
            source,
        });
    }
    let before: Vec<i64> = rows.iter().map(|r| r.0).collect();
    let mut pending: Pending = migrator
        .iter()
        .filter(|m| m.migration_type.is_up_migration() && !before.contains(&m.version))
        .map(|m| (m.version, m.no_tx))
        .collect();
    pending.sort_unstable();

    if pending.iter().any(|(_, no_tx)| *no_tx) {
        // A failed `CREATE INDEX CONCURRENTLY` leaves an invalid index; one that is already
        // here must not be blamed on (or hide) the migration about to run.
        let invalid = invalid_indexes(conn, schema).await.map_err(history)?;
        if let Some(index) = invalid.into_iter().next() {
            return Err(MigrateError::InvalidIndexBeforeMigration {
                schema: schema.to_owned(),
                crate_name: crate_name.to_owned(),
                index,
            });
        }
    }
    Ok(pending)
}

async fn apply(
    conn: &mut PgConnection,
    spec: &MigratorSpec,
    pending: Pending,
) -> Result<MigratorReport, MigrateError> {
    let schema = spec.schema().name();
    let crate_name = spec.crate_name();
    let history = |source| MigrateError::History {
        schema: schema.to_owned(),
        crate_name: crate_name.to_owned(),
        source,
    };
    let migrator = spec.migrator();

    let started = Instant::now();
    let mut applied = Vec::with_capacity(pending.len());
    for (version, no_tx) in pending {
        raw_sql(sql::BASELINE)
            .execute(&mut *conn)
            .await
            .map_err(history)?;
        // `run_direct` is what `run` calls; going through it avoids sqlx's higher-ranked `Acquire`
        // bound, which makes the future of `run_all` not provably `Send`. With a target it applies
        // exactly the one pending version (earlier ones are already applied).
        let result = migrator.run_direct(Some(version), &mut *conn, false).await;
        if no_tx && result.is_err() {
            let invalid = invalid_indexes(conn, schema).await.map_err(history)?;
            if let Some(index) = invalid.into_iter().next() {
                return Err(MigrateError::InvalidIndex {
                    schema: schema.to_owned(),
                    crate_name: crate_name.to_owned(),
                    version,
                    index,
                    cause: result.err().map(|e| e.to_string()),
                });
            }
        }
        result.map_err(|source| MigrateError::Migration {
            schema: schema.to_owned(),
            crate_name: crate_name.to_owned(),
            version: failed_version(&source).or(Some(version)),
            source,
        })?;
        applied.push(version);
    }

    tracing::info!(
        schema,
        crate_name,
        versions = ?applied,
        elapsed_ms = elapsed_ms(started),
        "migrator finished"
    );
    Ok(MigratorReport {
        schema: schema.to_owned(),
        crate_name: crate_name.to_owned(),
        applied,
    })
}

/// Creates the history table with sqlx's own statement and, in the same commit, revokes writes on
/// it from the schema role (default privileges granted them), so it is never writable by that role,
/// even if the first migration fails.
async fn secure_history_table(
    conn: &mut PgConnection,
    spec: &MigratorSpec,
    table: &str,
) -> Result<(), sqlx::Error> {
    let mut tx = conn.begin().await?;
    Migrate::ensure_migrations_table(&mut *tx, table)
        .await
        .map_err(|e| match e {
            SqlxMigrateError::Execute(e) | SqlxMigrateError::ExecuteMigration(e, _) => e,
            other => sqlx::Error::Configuration(Box::new(other)),
        })?;
    let quoted = format!(
        "{}.{}",
        ident(spec.schema().name()),
        ident("_sqlx_migrations")
    );
    let revoke = sql::REVOKE_HISTORY
        .replace("{table}", &quoted)
        .replace("{role}", &ident(&spec.schema().role()));
    raw_sql(AssertSqlSafe(revoke)).execute(&mut *tx).await?;
    tx.commit().await
}

async fn invalid_indexes(
    conn: &mut PgConnection,
    schema: &str,
) -> Result<Vec<String>, sqlx::Error> {
    query_scalar(INVALID_INDEXES)
        .bind(schema)
        .fetch_all(conn)
        .await
}

/// `(version, checksum, success)` of every history row, ascending.
type AppliedRow = (i64, Vec<u8>, bool);

async fn applied_rows(
    conn: &mut PgConnection,
    table: &str,
) -> Result<Vec<AppliedRow>, sqlx::Error> {
    query_as(AssertSqlSafe(format!(
        "SELECT version, checksum, success FROM {table} ORDER BY version"
    )))
    .fetch_all(conn)
    .await
}

/// The error sqlx's `Migrator::run` would give for the applied history, if any: a row that did not
/// succeed ([`Dirty`](SqlxMigrateError::Dirty)), then, in version order, an applied version the
/// migrator does not embed ([`VersionMissing`](SqlxMigrateError::VersionMissing)) or one whose
/// checksum differs ([`VersionMismatch`](SqlxMigrateError::VersionMismatch)).
fn validate_applied(
    migrator: &sqlx::migrate::Migrator,
    rows: &[AppliedRow],
) -> Option<SqlxMigrateError> {
    if let Some((version, _, _)) = rows.iter().find(|r| !r.2) {
        return Some(SqlxMigrateError::Dirty(*version));
    }
    for (version, checksum, _) in rows {
        let embedded = migrator
            .iter()
            .find(|m| m.migration_type.is_up_migration() && m.version == *version);
        match embedded {
            None => return Some(SqlxMigrateError::VersionMissing(*version)),
            Some(m) if m.checksum.as_ref() != checksum.as_slice() => {
                return Some(SqlxMigrateError::VersionMismatch(*version));
            }
            Some(_) => {}
        }
    }
    None
}

fn failed_version(e: &SqlxMigrateError) -> Option<i64> {
    match e {
        SqlxMigrateError::ExecuteMigration(_, v)
        | SqlxMigrateError::VersionMissing(v)
        | SqlxMigrateError::VersionMismatch(v)
        | SqlxMigrateError::VersionNotPresent(v)
        | SqlxMigrateError::VersionTooOld(v, _)
        | SqlxMigrateError::VersionTooNew(v, _)
        | SqlxMigrateError::Dirty(v) => Some(*v),
        _ => None,
    }
}

fn elapsed_ms(since: Instant) -> u64 {
    u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX)
}
