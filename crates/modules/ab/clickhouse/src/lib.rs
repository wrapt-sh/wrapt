//! The A/B tests module's ClickHouse schema (ADR-0071 section 6, DT10 plan D1 and D14).
//!
//! Plain data only: the migration files are embedded with `include_str!` and described by
//! [`SCHEMA`]. Database names in the SQL are placeholders (`${experiments}`, `${analytics}`) that the
//! migration runner of `wrapt-clickhouse` substitutes; `wrapt-app` maps [`SCHEMA`] to its
//! `SchemaSpec`. The files are linted by `cargo xtask arch-check` (see `clickhouse.toml`).
#![warn(missing_docs)]

/// One migration file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Migration {
    /// The 14-digit timestamp of the file name.
    pub version: u64,
    /// The slug of the file name.
    pub name: &'static str,
    /// The SQL as written, with `${database}` placeholders.
    pub sql: &'static str,
}

/// The schema one module owns in ClickHouse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Schema {
    /// The owning module.
    pub owner: &'static str,
    /// Placeholders of the databases the schema owns.
    pub databases: &'static [&'static str],
    /// Placeholder of the database that holds the `schema_migrations` ledger.
    pub ledger_database: &'static str,
    /// The migrations, in version order.
    pub migrations: &'static [Migration],
}

/// The A/B tests schema. Its migrations read `analytics.experiment_exposures`, so the analytics
/// schema must be registered (and migrated) first.
pub const SCHEMA: Schema = Schema {
    owner: "ab",
    databases: &["experiments"],
    ledger_database: "experiments",
    migrations: &[
        Migration {
            version: 20261028160000,
            name: "exposures_first",
            sql: include_str!("../migrations/20261028160000_exposures_first.sql"),
        },
        Migration {
            version: 20261028170000,
            name: "exposures_first_ttl",
            sql: include_str!("../migrations/20261028170000_exposures_first_ttl.sql"),
        },
    ],
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::path::Path;

    fn files() -> Vec<String> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .expect("migrations directory")
            .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn the_embedded_list_equals_the_files_on_disk() {
        let embedded: Vec<String> = SCHEMA
            .migrations
            .iter()
            .map(|m| format!("{}_{}.sql", m.version, m.name))
            .collect();
        assert_eq!(embedded, files());
        assert_eq!(embedded.len(), 2);
    }

    #[test]
    fn versions_are_unique_and_increasing_with_14_digits() {
        let versions: Vec<u64> = SCHEMA.migrations.iter().map(|m| m.version).collect();
        assert!(versions.windows(2).all(|w| w[0] < w[1]), "{versions:?}");
        assert!(versions.iter().all(|v| v.to_string().len() == 14));
        let names: BTreeSet<_> = SCHEMA.migrations.iter().map(|m| m.name).collect();
        assert_eq!(names.len(), SCHEMA.migrations.len());
    }

    #[test]
    fn databases_are_written_as_placeholders_only() {
        for m in SCHEMA.migrations {
            let mut code: String = m
                .sql
                .lines()
                .filter(|l| !l.trim_start().starts_with("--"))
                .collect::<Vec<_>>()
                .join("\n");
            for db in SCHEMA.databases {
                code = code.replace(&format!("${{{db}}}."), "");
            }
            for db in SCHEMA.databases {
                assert!(
                    !code.contains(&format!("{db}.")),
                    "{} has a literal {db}. reference",
                    m.name
                );
            }
        }
    }

    #[test]
    fn the_exposure_table_is_in_the_read_contract_and_the_view_keeps_production_only() {
        let toml =
            std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("clickhouse.toml"))
                .expect("clickhouse.toml");
        assert!(toml.contains("\"experiments.exposures_first\""));
        let sql = SCHEMA.migrations[0].sql;
        // The view and the backfill carry the same filter, and nothing alters
        // the view afterwards.
        assert_eq!(
            sql.matches("WHERE environment = 'production' AND is_internal = 0")
                .count(),
            2
        );
        let code: String = sql
            .lines()
            .filter(|l| !l.trim_start().starts_with("--"))
            .collect();
        assert!(!code.contains("MODIFY QUERY"));
        let ttl = SCHEMA.migrations[1].sql;
        assert!(ttl.contains("MODIFY TTL toDateTime(first_ts) + INTERVAL 25 MONTH DELETE"));
    }

    #[test]
    fn the_ledger_database_is_owned() {
        assert!(SCHEMA.databases.contains(&SCHEMA.ledger_database));
    }
}
