//! The revenue module's ClickHouse schema (ADR-0073, ADR-0074, DT7b plan D0 and D5).
//!
//! Plain data only: the migration files are embedded with `include_str!` and described by
//! [`SCHEMA`]. Database names in the SQL are placeholders (`${revenue_raw}`, `${revenue_dict}`, `${revenue_api}`) that the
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

/// The revenue schema.
pub const SCHEMA: Schema = Schema {
    owner: "revenue",
    databases: &["revenue_raw", "revenue_dict", "revenue_api"],
    ledger_database: "revenue_raw",
    migrations: &[
        Migration {
            version: 20261028120000,
            name: "databases",
            sql: include_str!("../migrations/20261028120000_databases.sql"),
        },
        Migration {
            version: 20261028120100,
            name: "raw_stripe",
            sql: include_str!("../migrations/20261028120100_raw_stripe.sql"),
        },
        Migration {
            version: 20261028120200,
            name: "dict",
            sql: include_str!("../migrations/20261028120200_dict.sql"),
        },
        Migration {
            version: 20261028130000,
            name: "checkout_sessions",
            sql: include_str!("../migrations/20261028130000_checkout_sessions.sql"),
        },
        Migration {
            version: 20261028130100,
            name: "dict_push",
            sql: include_str!("../migrations/20261028130100_dict_push.sql"),
        },
        Migration {
            version: 20261028130200,
            name: "api",
            sql: include_str!("../migrations/20261028130200_api.sql"),
        },
        Migration {
            version: 20261112100000,
            name: "price_catalog",
            sql: include_str!("../migrations/20261112100000_price_catalog.sql"),
        },
        Migration {
            version: 20261113130000,
            name: "source_project",
            sql: include_str!("../migrations/20261113130000_source_project.sql"),
        },
    ],
};

/// Every table the purge empties (PL7, ADR-0115): `(database placeholder, table)`. The
/// `schema_migrations` ledger, the views and the dictionaries are not listed: the ledger stays, the
/// views answer zero rows once the tables are empty and the dictionaries reload from their tables.
/// A test compares the list with the `CREATE TABLE` statements of the migrations, so a new table
/// cannot be forgotten.
pub const PURGE_TABLES: &[(&str, &str)] = &[
    ("revenue_raw", "stripe_customers"),
    ("revenue_raw", "stripe_products"),
    ("revenue_raw", "stripe_prices"),
    ("revenue_raw", "stripe_subscriptions"),
    ("revenue_raw", "stripe_subscription_items"),
    ("revenue_raw", "stripe_invoices"),
    ("revenue_raw", "stripe_invoice_lines"),
    ("revenue_raw", "stripe_charges"),
    ("revenue_raw", "stripe_refunds"),
    ("revenue_raw", "stripe_balance_transactions"),
    ("revenue_raw", "stripe_credit_notes"),
    ("revenue_raw", "stripe_checkout_sessions"),
    ("revenue_dict", "seat_settings"),
    ("revenue_dict", "price_overrides"),
    ("revenue_dict", "source_project"),
    ("revenue_dict", "exclusions"),
    ("revenue_dict", "subscription_mrr_overrides"),
    ("revenue_dict", "customer_links"),
    ("revenue_api", "publication"),
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::path::Path;

    fn files() -> BTreeSet<String> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
        std::fs::read_dir(dir)
            .expect("migrations directory")
            .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn versions_are_strictly_increasing_with_14_digits() {
        let versions: Vec<u64> = SCHEMA.migrations.iter().map(|m| m.version).collect();
        assert!(versions.windows(2).all(|w| w[0] < w[1]), "{versions:?}");
        assert!(versions.iter().all(|v| v.to_string().len() == 14));
    }

    #[test]
    fn the_embedded_list_equals_the_files_on_disk() {
        let embedded: BTreeSet<String> = SCHEMA
            .migrations
            .iter()
            .map(|m| format!("{}_{}.sql", m.version, m.name))
            .collect();
        assert_eq!(embedded, files());
        assert_eq!(embedded.len(), 8);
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
    fn the_purge_list_equals_the_tables_of_the_migrations() {
        let mut created = BTreeSet::new();
        for m in SCHEMA.migrations {
            for line in m.sql.lines().map(str::trim_start) {
                let Some(rest) = line.strip_prefix("CREATE TABLE IF NOT EXISTS ${") else {
                    continue;
                };
                let (db, table) = rest.split_once("}.").expect("a qualified table name");
                let table = table.split_whitespace().next().expect("a table name");
                created.insert((db.to_owned(), table.to_owned()));
            }
        }
        let listed: BTreeSet<(String, String)> = PURGE_TABLES
            .iter()
            .map(|(db, table)| ((*db).to_owned(), (*table).to_owned()))
            .collect();
        assert_eq!(listed, created);
        assert_eq!(listed.len(), PURGE_TABLES.len(), "no duplicate");
        assert!(
            PURGE_TABLES
                .iter()
                .all(|(db, _)| SCHEMA.databases.contains(db))
        );
    }
}
