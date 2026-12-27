//! [`MigratorSpec`]: one crate's migrator and its schema.

use std::path::Path;
use std::sync::Arc;

use sqlx::AssertSqlSafe;
use sqlx::SqlSafeStr;
use sqlx::migrate::{Migration, MigrationType, Migrator};

use crate::Schema;

/// Why a spec could not be built.
#[derive(Debug, thiserror::Error)]
pub enum SpecError {
    /// The migration directory could not be read.
    #[error("cannot load migrations from `{dir}`: {source}")]
    Load {
        /// The directory.
        dir: String,
        /// sqlx's error.
        #[source]
        source: sqlx::migrate::MigrateError,
    },
}

#[derive(Debug, Clone)]
enum Source {
    Static(&'static Migrator),
    Shared(Arc<Migrator>),
}

/// A crate's schema, package name and sqlx migrator.
///
/// Crates build theirs with [`MigratorSpec::new`] from the `static MIGRATOR` that
/// `sqlx::migrate!()` produces (its `sqlx.toml` sets the history table to
/// `<schema>._sqlx_migrations`). [`from_dir`](Self::from_dir) and
/// [`from_migrations`](Self::from_migrations) build specs at run time for the test kit and tests.
#[derive(Debug, Clone)]
pub struct MigratorSpec {
    schema: Schema,
    crate_name: String,
    source: Source,
}

impl MigratorSpec {
    /// A spec over an embedded migrator.
    #[must_use]
    pub fn new(schema: Schema, crate_name: &str, migrator: &'static Migrator) -> Self {
        Self {
            schema,
            crate_name: crate_name.to_owned(),
            source: Source::Static(migrator),
        }
    }

    /// Loads the migrations in `dir` with sqlx's runtime resolver (the one `migrate!()` uses at
    /// compile time, so versions and checksums agree) and puts the history table in the schema.
    ///
    /// # Errors
    /// [`SpecError::Load`] when the directory cannot be read or a file name is malformed.
    pub async fn from_dir(schema: Schema, crate_name: &str, dir: &Path) -> Result<Self, SpecError> {
        let mut migrator =
            Migrator::new(dir.to_path_buf())
                .await
                .map_err(|source| SpecError::Load {
                    dir: dir.display().to_string(),
                    source,
                })?;
        migrator.dangerous_set_table_name(history_table(&schema));
        Ok(Self {
            schema,
            crate_name: crate_name.to_owned(),
            source: Source::Shared(Arc::new(migrator)),
        })
    }

    /// A spec over in-memory `(version, sql)` pairs. A script that starts with `-- no-transaction`
    /// runs outside a transaction, as with sqlx files.
    #[must_use]
    pub fn from_migrations(schema: Schema, crate_name: &str, migrations: &[(i64, &str)]) -> Self {
        let list = migrations
            .iter()
            .map(|(version, sql)| {
                Migration::new(
                    *version,
                    format!("m{version}").into(),
                    MigrationType::Simple,
                    AssertSqlSafe((*sql).to_owned()).into_sql_str(),
                    sql.starts_with("-- no-transaction"),
                )
            })
            .collect();
        let mut migrator = Migrator::with_migrations(list);
        migrator.dangerous_set_table_name(history_table(&schema));
        Self {
            schema,
            crate_name: crate_name.to_owned(),
            source: Source::Shared(Arc::new(migrator)),
        }
    }

    /// The schema the crate owns.
    #[must_use]
    pub fn schema(&self) -> &Schema {
        &self.schema
    }

    /// The Cargo package name.
    #[must_use]
    pub fn crate_name(&self) -> &str {
        &self.crate_name
    }

    /// The sqlx migrator.
    #[must_use]
    pub fn migrator(&self) -> &Migrator {
        match &self.source {
            Source::Static(m) => m,
            Source::Shared(m) => m,
        }
    }
}

/// `<schema>._sqlx_migrations`, the history table every migrator must use.
pub(crate) fn history_table(schema: &Schema) -> String {
    format!("{}._sqlx_migrations", schema.name())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn from_dir_matches_the_versions_and_checksums_sqlx_computes() {
        let dir = tempfile::tempdir().unwrap();
        let one = "SET lock_timeout = '5s';\nCREATE TABLE fx_t.a (id int);\n";
        let two = "-- no-transaction\nCREATE INDEX CONCURRENTLY i ON fx_t.a (id)";
        std::fs::write(dir.path().join("20261021000002_two.sql"), two).unwrap();
        std::fs::write(dir.path().join("20261021000001_one.sql"), one).unwrap();
        std::fs::write(dir.path().join("README.md"), "ignored").unwrap();

        let spec = MigratorSpec::from_dir(Schema::new("fx_t"), "wrapt-fixture-t", dir.path())
            .await
            .unwrap();
        assert_eq!(spec.schema().name(), "fx_t");
        assert_eq!(spec.crate_name(), "wrapt-fixture-t");
        assert_eq!(spec.migrator().table_name, "fx_t._sqlx_migrations");
        let got: Vec<_> = spec
            .migrator()
            .iter()
            .map(|m| (m.version, m.checksum.to_vec(), m.no_tx))
            .collect();
        let sha = |s: &str| {
            sqlx::migrate::Migration::new(
                0,
                "x".into(),
                MigrationType::Simple,
                AssertSqlSafe(s.to_owned()).into_sql_str(),
                false,
            )
            .checksum
            .to_vec()
        };
        assert_eq!(
            got,
            [
                (20_261_021_000_001, sha(one), false),
                (20_261_021_000_002, sha(two), true),
            ]
        );
    }

    #[tokio::test]
    async fn from_dir_reports_a_missing_directory() {
        let err = MigratorSpec::from_dir(
            Schema::new("fx_t"),
            "c",
            std::path::Path::new("/nonexistent/wrapt-migrations"),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("cannot load migrations"));
    }

    #[test]
    fn from_migrations_sets_the_table_and_no_tx_flag() {
        let spec = MigratorSpec::from_migrations(
            Schema::new("fx_t"),
            "c",
            &[(2, "-- no-transaction\nSELECT 1"), (1, "SELECT 1")],
        );
        assert_eq!(spec.migrator().table_name, "fx_t._sqlx_migrations");
        let m: Vec<_> = spec
            .migrator()
            .iter()
            .map(|m| (m.version, m.no_tx))
            .collect();
        assert_eq!(m, [(1, false), (2, true)]);
    }
}
