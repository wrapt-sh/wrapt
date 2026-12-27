//! What a move of the instance needs from the database (OV4f, plan D4, D6): the migrations each
//! schema has applied, the migrations the binary embeds and how a bundle's compare with them, and
//! emptying a database before a restore. The restore itself is `pg_restore` (a child process, run
//! by `wrapt-relocation`); [`migrate::prepare_roles`](crate::migrate::prepare_roles) creates the
//! roles and extensions it needs and no schema.
//!
//! Nothing here knows about the `relocation` schema: callers pass the schemas to keep.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use sqlx::{AssertSqlSafe, Connection, PgConnection, query_as, query_scalar, raw_sql};

use crate::migrate::MigrationPlan;

/// The role that owns every platform schema.
const MIGRATOR_ROLE: &str = "harness_migrator";

/// One applied or embedded migration: its version and the checksum of its text, as lowercase hex.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct AppliedMigration {
    /// The migration's version.
    pub version: i64,
    /// The checksum, lowercase hex (sqlx stores it as bytea).
    pub checksum: String,
}

/// Migrations by schema, each list ascending by version.
pub type MigrationSet = BTreeMap<String, Vec<AppliedMigration>>;

/// Why a database call of a move failed.
#[derive(Debug, thiserror::Error)]
pub enum RelocationDbError {
    /// A statement failed.
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
    /// A schema is owned by a role other than the migrator, so the platform did not create it and
    /// will not drop it.
    #[error("schema `{schema}` is owned by `{owner}`, not harness_migrator; it is not dropped")]
    ForeignSchema {
        /// The schema.
        schema: String,
        /// Its owner.
        owner: String,
    },
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// The migrations each schema has applied (`success = true`), read from every
/// `<schema>._sqlx_migrations` in the database, except the schemas in `exclude`. A schema without
/// a history table is not listed.
///
/// # Errors
/// [`RelocationDbError::Database`].
pub async fn applied_migrations(
    conn: &mut PgConnection,
    exclude: &[&str],
) -> Result<MigrationSet, RelocationDbError> {
    let schemas: Vec<String> = query_scalar(
        "SELECT n.nspname::text FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE c.relname = '_sqlx_migrations' AND c.relkind = 'r' ORDER BY 1",
    )
    .fetch_all(&mut *conn)
    .await?;
    let mut out = MigrationSet::new();
    for schema in schemas {
        if exclude.contains(&schema.as_str()) {
            continue;
        }
        // Schema names reach SQL only from the catalog, quoted as identifiers.
        let table = format!("\"{}\".\"_sqlx_migrations\"", schema.replace('"', "\"\""));
        let rows: Vec<(i64, Vec<u8>)> = query_as(AssertSqlSafe(format!(
            "SELECT version, checksum FROM {table} WHERE success ORDER BY version"
        )))
        .fetch_all(&mut *conn)
        .await?;
        out.insert(
            schema,
            rows.into_iter()
                .map(|(version, checksum)| AppliedMigration {
                    version,
                    checksum: hex(&checksum),
                })
                .collect(),
        );
    }
    Ok(out)
}

/// The migrations the binary embeds, by schema, from `plan`.
#[must_use]
pub fn embedded_versions(plan: &MigrationPlan) -> MigrationSet {
    plan.specs()
        .iter()
        .map(|spec| {
            let mut list: Vec<AppliedMigration> = spec
                .migrator()
                .iter()
                .filter(|m| !m.migration_type.is_down_migration())
                .map(|m| AppliedMigration {
                    version: m.version,
                    checksum: hex(&m.checksum),
                })
                .collect();
            list.sort();
            (spec.schema().name().to_owned(), list)
        })
        .collect()
}

/// Why a bundle's migrations do not fit the binary that would restore them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MigrationProblem {
    /// The bundle has a migration the binary does not embed: the bundle is newer than the binary
    /// (`bundle_newer`).
    BundleNewer {
        /// The schema.
        schema: String,
        /// The version the binary lacks.
        version: i64,
    },
    /// The binary embeds the migration but its text differs (`bundle_incompatible`).
    ChecksumMismatch {
        /// The schema.
        schema: String,
        /// The version.
        version: i64,
    },
    /// The bundle has a schema the binary does not know (`unknown_schema`).
    UnknownSchema {
        /// The schema.
        schema: String,
    },
}

impl MigrationProblem {
    /// The failure reason code the move reports.
    #[must_use]
    pub const fn reason_code(&self) -> &'static str {
        match self {
            Self::BundleNewer { .. } => "bundle_newer",
            Self::ChecksumMismatch { .. } => "bundle_incompatible",
            Self::UnknownSchema { .. } => "unknown_schema",
        }
    }
}

impl std::fmt::Display for MigrationProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BundleNewer { schema, version } => write!(
                f,
                "the bundle has migration {version} of schema `{schema}`, which this version does not embed; upgrade this server first"
            ),
            Self::ChecksumMismatch { schema, version } => write!(
                f,
                "migration {version} of schema `{schema}` differs between the bundle and this version"
            ),
            Self::UnknownSchema { schema } => {
                write!(
                    f,
                    "the bundle has schema `{schema}`, which this version does not know"
                )
            }
        }
    }
}

/// Compares the migrations in a bundle with the ones the binary embeds: every
/// `{schema, version, checksum}` of the bundle must be embedded with the same checksum, and every
/// schema must be known. The binary may embed more (it is newer: the forward migrations run after
/// the restore). Problems come in the bundle's order (schema, then version).
#[must_use]
pub fn compare_bundle(bundle: &MigrationSet, embedded: &MigrationSet) -> Vec<MigrationProblem> {
    let mut problems = Vec::new();
    for (schema, list) in bundle {
        let Some(known) = embedded.get(schema) else {
            problems.push(MigrationProblem::UnknownSchema {
                schema: schema.clone(),
            });
            continue;
        };
        for m in list {
            match known.iter().find(|k| k.version == m.version) {
                None => problems.push(MigrationProblem::BundleNewer {
                    schema: schema.clone(),
                    version: m.version,
                }),
                Some(k) if k.checksum != m.checksum => {
                    problems.push(MigrationProblem::ChecksumMismatch {
                        schema: schema.clone(),
                        version: m.version,
                    });
                }
                Some(_) => {}
            }
        }
    }
    problems
}

/// Drops every schema the migrator owns except the ones in `keep` and `public`, and returns the
/// names it dropped. A schema owned by another role is a refusal
/// ([`RelocationDbError::ForeignSchema`]) found **before** anything is dropped: the platform did
/// not create it and will not remove it. Each schema is dropped in its own transaction
/// (`DROP SCHEMA ... CASCADE`), so a database with thousands of tables does not need a huge lock
/// table; an interrupted run is finished by running it again.
///
/// Extensions installed in `public` stay.
///
/// # Errors
/// [`RelocationDbError`].
pub async fn empty_database(
    conn: &mut PgConnection,
    keep: &[&str],
) -> Result<Vec<String>, RelocationDbError> {
    let schemas: Vec<(String, String)> = query_as(
        "SELECT nspname::text, pg_get_userbyid(nspowner)::text FROM pg_namespace \
         WHERE nspname NOT LIKE 'pg\\_%' AND nspname <> 'information_schema' \
         AND nspname <> 'public' ORDER BY nspname",
    )
    .fetch_all(&mut *conn)
    .await?;
    let doomed: Vec<String> = schemas
        .into_iter()
        .filter(|(name, _)| !keep.contains(&name.as_str()))
        .map(|(name, owner)| {
            if owner == MIGRATOR_ROLE {
                Ok(name)
            } else {
                Err(RelocationDbError::ForeignSchema {
                    schema: name,
                    owner,
                })
            }
        })
        .collect::<Result<_, _>>()?;
    for name in &doomed {
        let mut tx = conn.begin().await?;
        raw_sql("SET LOCAL lock_timeout = '30s'")
            .execute(&mut *tx)
            .await?;
        let statement = format!("DROP SCHEMA \"{}\" CASCADE", name.replace('"', "\"\""));
        raw_sql(AssertSqlSafe(statement)).execute(&mut *tx).await?;
        tx.commit().await?;
    }
    Ok(doomed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(items: &[(&str, &[(i64, &str)])]) -> MigrationSet {
        items
            .iter()
            .map(|(schema, list)| {
                (
                    (*schema).to_owned(),
                    list.iter()
                        .map(|(version, checksum)| AppliedMigration {
                            version: *version,
                            checksum: (*checksum).to_owned(),
                        })
                        .collect(),
                )
            })
            .collect()
    }

    #[test]
    fn a_bundle_that_the_binary_embeds_fully_has_no_problem_even_when_the_binary_is_newer() {
        let embedded = set(&[("a", &[(1, "aa"), (2, "bb"), (3, "cc")])]);
        let bundle = set(&[("a", &[(1, "aa"), (2, "bb")])]);
        assert!(compare_bundle(&bundle, &embedded).is_empty());
        assert!(compare_bundle(&MigrationSet::new(), &embedded).is_empty());
    }

    #[test]
    fn a_newer_version_a_checksum_mismatch_and_an_unknown_schema_are_each_reported() {
        let embedded = set(&[("a", &[(1, "aa"), (2, "bb")]), ("b", &[(1, "dd")])]);
        let bundle = set(&[
            ("a", &[(1, "aa"), (2, "XX"), (3, "cc")]),
            ("b", &[(1, "dd")]),
            ("z", &[(1, "ee")]),
        ]);
        let problems = compare_bundle(&bundle, &embedded);
        assert_eq!(
            problems,
            [
                MigrationProblem::ChecksumMismatch {
                    schema: "a".into(),
                    version: 2
                },
                MigrationProblem::BundleNewer {
                    schema: "a".into(),
                    version: 3
                },
                MigrationProblem::UnknownSchema { schema: "z".into() },
            ]
        );
        let codes: Vec<_> = problems.iter().map(MigrationProblem::reason_code).collect();
        assert_eq!(
            codes,
            ["bundle_incompatible", "bundle_newer", "unknown_schema"]
        );
        let text = problems[1].to_string();
        assert!(
            text.contains("migration 3") && text.contains("schema `a`"),
            "{text}"
        );
    }
}
