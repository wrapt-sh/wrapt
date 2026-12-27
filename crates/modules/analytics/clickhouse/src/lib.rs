//! The analytics module's ClickHouse schema (ADR-0061, DT2 plan D1 and D5).
//!
//! Plain data only: the migration files are embedded with `include_str!` and described by
//! [`SCHEMA`]. Database names in the SQL are placeholders (`${analytics}`, `${dim}`) that the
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

/// The analytics schema.
pub const SCHEMA: Schema = Schema {
    owner: "analytics",
    databases: &["analytics", "dim"],
    ledger_database: "analytics",
    migrations: &[
        Migration {
            version: 20261027100000,
            name: "databases",
            sql: include_str!("../migrations/20261027100000_databases.sql"),
        },
        Migration {
            version: 20261027100100,
            name: "events",
            sql: include_str!("../migrations/20261027100100_events.sql"),
        },
        Migration {
            version: 20261027100200,
            name: "erased_subjects",
            sql: include_str!("../migrations/20261027100200_erased_subjects.sql"),
        },
        Migration {
            version: 20261027100300,
            name: "experiment_exposures",
            sql: include_str!("../migrations/20261027100300_experiment_exposures.sql"),
        },
        Migration {
            version: 20261027100400,
            name: "ingest_batches",
            sql: include_str!("../migrations/20261027100400_ingest_batches.sql"),
        },
        Migration {
            version: 20261027100500,
            name: "sessions",
            sql: include_str!("../migrations/20261027100500_sessions.sql"),
        },
        Migration {
            version: 20261027100600,
            name: "identity",
            sql: include_str!("../migrations/20261027100600_identity.sql"),
        },
        Migration {
            version: 20261027100700,
            name: "side_channels",
            sql: include_str!("../migrations/20261027100700_side_channels.sql"),
        },
        Migration {
            version: 20261027100800,
            name: "metric_daily",
            sql: include_str!("../migrations/20261027100800_metric_daily.sql"),
        },
        Migration {
            version: 20261027100900,
            name: "dim",
            sql: include_str!("../migrations/20261027100900_dim.sql"),
        },
        Migration {
            version: 20261027110000,
            name: "ingest_receipts",
            sql: include_str!("../migrations/20261027110000_ingest_receipts.sql"),
        },
        Migration {
            version: 20261028090000,
            name: "rollups",
            sql: include_str!("../migrations/20261028090000_rollups.sql"),
        },
        Migration {
            version: 20261028150000,
            name: "exposure_context",
            sql: include_str!("../migrations/20261028150000_exposure_context.sql"),
        },
        Migration {
            version: 20261029100000,
            name: "crm_dims",
            sql: include_str!("../migrations/20261029100000_crm_dims.sql"),
        },
        Migration {
            version: 20261029160300,
            name: "schema_reason",
            sql: include_str!("../migrations/20261029160300_schema_reason.sql"),
        },
        Migration {
            version: 20261029200000,
            name: "dt5c_company_dicts",
            sql: include_str!("../migrations/20261029200000_dt5c_company_dicts.sql"),
        },
        Migration {
            version: 20261029200100,
            name: "dt5c_touches",
            sql: include_str!("../migrations/20261029200100_dt5c_touches.sql"),
        },
        Migration {
            version: 20261029210000,
            name: "ingest_counters",
            sql: include_str!("../migrations/20261029210000_ingest_counters.sql"),
        },
        Migration {
            version: 20261113130000,
            name: "property_project",
            sql: include_str!("../migrations/20261113130000_property_project.sql"),
        },
        Migration {
            version: 20261113130100,
            name: "company_domains_by_project",
            sql: include_str!("../migrations/20261113130100_company_domains_by_project.sql"),
        },
        Migration {
            version: 20261205100000,
            name: "directory_dims",
            sql: include_str!("../migrations/20261205100000_directory_dims.sql"),
        },
    ],
};

/// The data tables a plugin purge truncates, as `(database placeholder, table)` (PL7, ADR-0115).
/// Together with [`KEPT_TABLES`] it names every table the migrations create; a test compares the
/// two lists with the migration files, so a new table cannot be forgotten.
pub const PURGE_TABLES: &[(&str, &str)] = &[
    ("analytics", "events"),
    ("analytics", "experiment_exposures"),
    ("analytics", "ingest_batches"),
    ("analytics", "ingest_side_batches"),
    ("analytics", "ingest_counters"),
    ("analytics", "sessions"),
    ("analytics", "persons"),
    ("analytics", "person_overrides"),
    ("analytics", "accounts"),
    ("analytics", "account_members"),
    ("analytics", "identity_links"),
    ("analytics", "identify_pii_queue"),
    ("analytics", "forward_context"),
    ("analytics", "metric_daily"),
    ("analytics", "pageviews_daily"),
    ("analytics", "sessions_hourly"),
    ("dim", "account_company"),
    ("dim", "company_domains"),
    ("dim", "company_domains_by_project"),
    ("dim", "person_email"),
    ("dim", "crm_company_firmographics"),
    ("dim", "crm_companies"),
    ("dim", "crm_company_facets"),
    ("dim", "directory_companies"),
    ("dim", "company_redirects"),
    ("dim", "property_project"),
];

/// The tables a purge keeps: the erasure ledger (`erased_subjects`) and the consent evidence
/// (`consent_records`), both a legal obligation (ADR-0019, ADR-0068).
pub const KEPT_TABLES: &[(&str, &str)] = &[
    ("analytics", "erased_subjects"),
    ("analytics", "consent_records"),
];

/// The dictionaries over the purged tables; a purge reloads them so they hold nothing stale.
pub const DICTIONARIES: &[(&str, &str)] = &[
    ("analytics", "person_overrides_dict"),
    ("analytics", "person_domain_dict"),
    ("analytics", "person_account_dict"),
    ("dim", "account_company_dict"),
    ("dim", "company_domains_dict"),
    ("dim", "company_redirects_dict"),
    ("dim", "company_domains_by_project_dict"),
    ("dim", "property_project_dict"),
];

/// The prefix of the staging tables the compaction job creates (`events_compact_<week>`).
pub const STAGING_PREFIX: &str = "events_compact_";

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
        assert_eq!(embedded.len(), 21);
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
    fn the_ledger_database_is_owned() {
        assert!(SCHEMA.databases.contains(&SCHEMA.ledger_database));
    }

    #[test]
    fn purge_and_kept_tables_are_exactly_the_tables_the_migrations_create() {
        let mut created: BTreeSet<(String, String)> = BTreeSet::new();
        for m in SCHEMA.migrations {
            for line in m.sql.lines() {
                let line = line.trim_start();
                let Some(rest) = line
                    .strip_prefix("CREATE TABLE IF NOT EXISTS ${")
                    .or_else(|| line.strip_prefix("CREATE TABLE ${"))
                else {
                    continue;
                };
                let (db, name) = rest.split_once("}.").expect("a database placeholder");
                let name: String = name
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect();
                created.insert((db.to_owned(), name));
            }
        }
        let listed: BTreeSet<(String, String)> = PURGE_TABLES
            .iter()
            .chain(KEPT_TABLES)
            .map(|(d, t)| ((*d).to_owned(), (*t).to_owned()))
            .collect();
        assert_eq!(created, listed);
        assert_eq!(
            listed.len(),
            PURGE_TABLES.len() + KEPT_TABLES.len(),
            "a table is listed twice"
        );
    }

    #[test]
    fn every_dictionary_the_migrations_create_is_listed() {
        let mut created: BTreeSet<(String, String)> = BTreeSet::new();
        for m in SCHEMA.migrations {
            for line in m.sql.lines() {
                let Some(rest) = line
                    .trim_start()
                    .strip_prefix("CREATE DICTIONARY IF NOT EXISTS ${")
                else {
                    continue;
                };
                let (db, name) = rest.split_once("}.").expect("a database placeholder");
                let name: String = name
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect();
                created.insert((db.to_owned(), name));
            }
        }
        let listed: BTreeSet<(String, String)> = DICTIONARIES
            .iter()
            .map(|(d, t)| ((*d).to_owned(), (*t).to_owned()))
            .collect();
        // The erasure dictionary reads the kept `erased_subjects` and is not reloaded.
        created.remove(&("analytics".to_owned(), "erased_subjects_dict".to_owned()));
        assert_eq!(created, listed);
    }
}
