//! The migration runner (plan D2).

mod ledger;
mod render;
mod split;

use std::any::Any;
use std::collections::BTreeMap;
use std::fmt;

use crate::{ClickHouse, ClickHouseError};

pub use ledger::LedgerEntry;
pub use render::{RenderError, checksum, render};
pub use split::split_statements;

/// One migration file: `migrations/<YYYYMMDDHHMMSS>_<snake_name>.sql`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Migration {
    /// The 14-digit timestamp of the file name.
    pub version: u64,
    /// The snake-case name after the timestamp.
    pub name: &'static str,
    /// The file text as written (placeholders not substituted).
    pub sql: &'static str,
}

/// Maps a database placeholder (`${analytics}`) to the actual database name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Databases(BTreeMap<String, String>);

impl Databases {
    /// Every placeholder is its own name (production and development).
    #[must_use]
    pub fn identity(names: &[&str]) -> Self {
        Self(
            names
                .iter()
                .map(|n| ((*n).to_owned(), (*n).to_owned()))
                .collect(),
        )
    }

    /// Every placeholder maps to `<prefix><placeholder>` (tests).
    #[must_use]
    pub fn with_prefix(prefix: &str, names: &[&str]) -> Self {
        Self(
            names
                .iter()
                .map(|n| ((*n).to_owned(), format!("{prefix}{n}")))
                .collect(),
        )
    }

    /// Adds or replaces one mapping.
    #[must_use]
    pub fn with(mut self, placeholder: &str, name: &str) -> Self {
        self.0.insert(placeholder.to_owned(), name.to_owned());
        self
    }

    /// The actual name of a placeholder.
    #[must_use]
    pub fn get(&self, placeholder: &str) -> Option<&str> {
        self.0.get(placeholder).map(String::as_str)
    }

    /// `(placeholder, actual name)` pairs in placeholder order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }
}

/// What one schema owner migrates: the databases it owns, the database that holds its ledger and
/// its migrations in version order. Plain data, so a module library can declare it without
/// depending on this crate's runtime.
#[derive(Debug, Clone, Copy)]
pub struct SchemaSpec {
    /// The owner (`analytics`); names the schema in reports and errors.
    pub owner: &'static str,
    /// The database placeholders the migrations use (`analytics`, `dim`).
    pub databases: &'static [&'static str],
    /// The placeholder of the database that holds `schema_migrations`.
    pub ledger_database: &'static str,
    /// The migrations in strictly increasing version order.
    pub migrations: &'static [Migration],
}

/// Why a lock could not be taken.
#[derive(Debug, Clone, thiserror::Error)]
#[error("cannot take the migration lock: {0}")]
pub struct LockError(pub String);

/// Held while a run migrates; dropping it releases the lock.
pub struct MigrationGuard(#[allow(dead_code)] Box<dyn Any + Send>);

impl MigrationGuard {
    /// Wraps whatever releases the lock when dropped (a mutex guard, a connection lease, ...).
    /// A lock that is released by closing a session (a Postgres session advisory lock) can wrap
    /// `()`.
    #[must_use]
    pub fn new(held: impl Any + Send) -> Self {
        Self(Box::new(held))
    }
}

impl fmt::Debug for MigrationGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MigrationGuard")
    }
}

/// Serializes migration runs of one ClickHouse deployment: ClickHouse DDL is not
/// transactional, so two runners interleaving `CREATE OR REPLACE` migrations could leave an old
/// definition installed. [`run`] acquires the lock before it reads the ledger and holds it until
/// the last ledger row is written; an unavailable lock is waited for, never skipped.
///
/// `wrapt-app` implements it with a Postgres session advisory lock (this crate does not know
/// sqlx); tests use [`crate::testing::InProcessLock`].
#[async_trait::async_trait]
pub trait MigrationLock: Send + Sync {
    /// Waits for the lock and returns the guard that holds it.
    async fn acquire(&self) -> Result<MigrationGuard, LockError>;
}

/// What [`run`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunReport {
    /// Versions applied by this run, in order.
    pub applied: Vec<u64>,
    /// Versions already applied with the same checksum.
    pub skipped: Vec<u64>,
}

/// The relation of the database to the embedded migrations ([`check`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SchemaState {
    /// Every embedded migration is applied with its checksum. `newer` lists applied versions this
    /// binary does not embed: the schema was moved on by a newer binary, which a rollback
    /// tolerates (review B1, ADR-0003); only [`run`] refuses it.
    Current {
        /// Applied versions this binary does not embed.
        newer: Vec<u64>,
    },
    /// Embedded migrations that are not applied yet.
    Behind {
        /// Their versions.
        pending: Vec<u64>,
    },
    /// Applied migrations whose checksum differs from the embedded file.
    Modified {
        /// Their versions.
        versions: Vec<u64>,
    },
}

/// Why a run or a check failed.
#[derive(Debug, Clone, thiserror::Error)]
pub enum MigrateError {
    /// The server could not be reached or rejected a ledger call.
    #[error(transparent)]
    ClickHouse(#[from] ClickHouseError),
    /// The migration lock could not be taken.
    #[error(transparent)]
    Lock(#[from] LockError),
    /// The spec is malformed (versions not increasing, ledger database not declared, ...).
    #[error("invalid schema `{owner}`: {reason}")]
    InvalidSpec {
        /// The spec's owner.
        owner: &'static str,
        /// What is wrong.
        reason: String,
    },
    /// A migration file could not be rendered.
    #[error("migration {version} ({name}): {source}")]
    Render {
        /// The migration version.
        version: u64,
        /// The migration name.
        name: &'static str,
        /// What is wrong.
        source: RenderError,
    },
    /// Applied migrations differ from the embedded files. Nothing was applied.
    #[error("applied migrations were modified after they ran: versions {versions:?}")]
    Modified {
        /// The versions.
        versions: Vec<u64>,
    },
    /// The ledger holds versions this binary does not embed: the database is newer than the code.
    /// Nothing was applied.
    #[error(
        "the ledger holds versions this binary does not embed: {versions:?} \
         (the database is newer than the code)"
    )]
    Unknown {
        /// The versions.
        versions: Vec<u64>,
    },
    /// A statement failed. Earlier statements of the migration stay applied; the next run starts
    /// the migration again from its first statement.
    #[error("migration {version} ({name}) failed at statement {statement}: {source}")]
    Statement {
        /// The migration version.
        version: u64,
        /// The migration name.
        name: &'static str,
        /// 1-based position of the failed statement.
        statement: usize,
        /// The ClickHouse error.
        source: ClickHouseError,
    },
}

fn validate(spec: &SchemaSpec, dbs: &Databases) -> Result<(), MigrateError> {
    let invalid = |reason: String| MigrateError::InvalidSpec {
        owner: spec.owner,
        reason,
    };
    if !spec.databases.contains(&spec.ledger_database) {
        return Err(invalid(format!(
            "ledger database `{}` is not among its databases",
            spec.ledger_database
        )));
    }
    for placeholder in spec.databases {
        let name = dbs
            .get(placeholder)
            .ok_or_else(|| invalid(format!("no database name for `${{{placeholder}}}`")))?;
        if !render::valid_name(name) {
            return Err(invalid(format!("invalid database name `{name}`")));
        }
    }
    if spec
        .migrations
        .windows(2)
        .any(|w| w[0].version >= w[1].version)
    {
        return Err(invalid(
            "migration versions must be strictly increasing".to_owned(),
        ));
    }
    Ok(())
}

/// What the ledger says about the embedded migrations.
struct Comparison {
    applied: Vec<u64>,
    pending: Vec<u64>,
    modified: Vec<u64>,
    newer: Vec<u64>,
}

async fn compare(
    ch: &ClickHouse,
    spec: &SchemaSpec,
    dbs: &Databases,
) -> Result<Comparison, MigrateError> {
    let ledger_db = dbs.get(spec.ledger_database).unwrap_or_default();
    let entries = ledger::read(ch, ledger_db).await?;
    let mut cmp = Comparison {
        applied: Vec::new(),
        pending: Vec::new(),
        modified: Vec::new(),
        newer: Vec::new(),
    };
    for migration in spec.migrations {
        match entries.iter().find(|e| e.version == migration.version) {
            None => cmp.pending.push(migration.version),
            Some(entry) if entry.checksum == checksum(migration.sql) => {
                cmp.applied.push(migration.version);
            }
            Some(_) => cmp.modified.push(migration.version),
        }
    }
    cmp.newer = entries
        .iter()
        .map(|e| e.version)
        .filter(|v| spec.migrations.iter().all(|m| m.version != *v))
        .collect();
    Ok(cmp)
}

/// Applies the pending migrations of `spec` in version order, forward only.
///
/// Takes `lock` before it reads the ledger and holds it until the last ledger row is written.
/// Refuses, applying nothing, a ledger that holds a version this binary does not
/// embed ([`MigrateError::Unknown`]) or a changed checksum
/// ([`MigrateError::Modified`]). A migration that fails half way has no ledger row and is
/// executed again from its first statement by the next run, so its statements must be
/// idempotent.
///
/// # Errors
/// See [`MigrateError`].
pub async fn run(
    ch: &ClickHouse,
    spec: &SchemaSpec,
    dbs: &Databases,
    lock: &dyn MigrationLock,
) -> Result<RunReport, MigrateError> {
    validate(spec, dbs)?;
    // Render every file first: a bad placeholder fails before anything is applied.
    let mut rendered = Vec::with_capacity(spec.migrations.len());
    for migration in spec.migrations {
        let sql = render(migration.sql, dbs).map_err(|source| MigrateError::Render {
            version: migration.version,
            name: migration.name,
            source,
        })?;
        rendered.push(split_statements(&sql));
    }

    let _guard = lock.acquire().await?;
    let ledger_db = dbs.get(spec.ledger_database).unwrap_or_default();
    ledger::ensure(ch, ledger_db).await?;
    let cmp = compare(ch, spec, dbs).await?;
    if !cmp.newer.is_empty() {
        return Err(MigrateError::Unknown {
            versions: cmp.newer,
        });
    }
    if !cmp.modified.is_empty() {
        return Err(MigrateError::Modified {
            versions: cmp.modified,
        });
    }

    let mut report = RunReport {
        applied: Vec::new(),
        skipped: cmp.applied,
    };
    for (migration, statements) in spec.migrations.iter().zip(&rendered) {
        if !cmp.pending.contains(&migration.version) {
            continue;
        }
        for (i, statement) in statements.iter().enumerate() {
            ch.execute(statement)
                .await
                .map_err(|source| MigrateError::Statement {
                    version: migration.version,
                    name: migration.name,
                    statement: i + 1,
                    source,
                })?;
        }
        ledger::record(
            ch,
            ledger_db,
            migration.version,
            migration.name,
            &checksum(migration.sql),
        )
        .await?;
        tracing::info!(
            owner = spec.owner,
            version = migration.version,
            name = migration.name,
            "applied ClickHouse migration"
        );
        report.applied.push(migration.version);
    }
    Ok(report)
}

/// Compares the ledger with the embedded migrations without changing anything (the startup
/// check). A database that was never migrated is [`SchemaState::Behind`].
///
/// # Errors
/// [`MigrateError::ClickHouse`] when the server cannot be reached.
pub async fn check(
    ch: &ClickHouse,
    spec: &SchemaSpec,
    dbs: &Databases,
) -> Result<SchemaState, MigrateError> {
    validate(spec, dbs)?;
    let cmp = compare(ch, spec, dbs).await?;
    Ok(if !cmp.modified.is_empty() {
        SchemaState::Modified {
            versions: cmp.modified,
        }
    } else if !cmp.pending.is_empty() {
        SchemaState::Behind {
            pending: cmp.pending,
        }
    } else {
        SchemaState::Current { newer: cmp.newer }
    })
}
