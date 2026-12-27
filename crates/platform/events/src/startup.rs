//! The startup check (plan D4): every module role can write to the outbox and the audit trail.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;

use sqlx::PgPool;
use wrapt_core::error::{ErrorCode, HasErrorCode};
use wrapt_db::{Db, Schema};

use crate::AUDIT_SCHEMA;
use crate::grants::{GrantKind, required_grants};

/// Table privileges a role could hold; the ones `grants.toml` does not list are only warned about.
const TABLE_PRIVILEGES: [&str; 7] = [
    "SELECT",
    "INSERT",
    "UPDATE",
    "DELETE",
    "TRUNCATE",
    "REFERENCES",
    "TRIGGER",
];

/// One problem found by [`check_database`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartupProblem {
    /// A module's role does not exist.
    RoleMissing(String),
    /// A role lacks a privilege on `events` or `audit` that `grants.toml` lists for the schema.
    MissingSchemaPrivilege {
        /// The role.
        role: String,
        /// The schema (`events` or `audit`).
        schema: String,
        /// The privilege (`USAGE`).
        privilege: String,
    },
    /// A role lacks a privilege that `grants.toml` lists for a table.
    MissingTablePrivilege {
        /// The role.
        role: String,
        /// The qualified table.
        table: String,
        /// The privilege.
        privilege: String,
    },
    /// The database could not be asked.
    Database(String),
}

impl fmt::Display for StartupProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RoleMissing(role) => write!(f, "role {role} does not exist"),
            Self::MissingSchemaPrivilege {
                role,
                schema,
                privilege,
            } => write!(f, "role {role} lacks {privilege} on schema {schema}"),
            Self::MissingTablePrivilege {
                role,
                table,
                privilege,
            } => write!(f, "role {role} lacks {privilege} on {table}"),
            Self::Database(e) => write!(f, "database: {e}"),
        }
    }
}

/// The problems [`check_database`] found, all at once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupCheckError {
    /// What is wrong; never empty.
    pub problems: Vec<StartupProblem>,
}

impl fmt::Display for StartupCheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the events schema check found {} problem(s)",
            self.problems.len()
        )?;
        for p in &self.problems {
            write!(f, "\n  - {p}")?;
        }
        Ok(())
    }
}

impl std::error::Error for StartupCheckError {}

impl HasErrorCode for StartupCheckError {
    fn error_code(&self) -> ErrorCode {
        ErrorCode::Internal
    }
}

/// Checks the roles of `module_schemas` against `grants.toml` and reports every problem at once:
/// a role that does not exist, a missing `USAGE` on `events` or `audit`, and a table privilege
/// from `grants.toml`. Extra privileges are logged as warnings. The audit schema itself is
/// skipped; the events role is checked for its audit grants.
///
/// It uses the `has_*_privilege` functions, which see inherited privileges and every role. They run
/// set-based, once for all roles, so the number of statements does not depend on the modules.
///
/// # Errors
/// [`StartupCheckError`] listing the problems; a database failure is one of them.
#[tracing::instrument(skip_all, fields(modules = module_schemas.len()))]
pub async fn check_database(db: &Db, module_schemas: &[Schema]) -> Result<(), StartupCheckError> {
    let mut problems = Vec::new();
    let roles: Vec<String> = module_schemas
        .iter()
        .filter(|schema| **schema != AUDIT_SCHEMA)
        .map(Schema::role)
        .collect();
    if let Err(e) = collect(db.pool(), &roles, &mut problems).await {
        problems.push(StartupProblem::Database(
            wrapt_db::DbError::from_sqlx(e).to_string(),
        ));
    }
    if problems.is_empty() {
        Ok(())
    } else {
        tracing::warn!(problems = problems.len(), "events startup check failed");
        Err(StartupCheckError { problems })
    }
}

async fn collect(
    pool: &PgPool,
    roles: &[String],
    problems: &mut Vec<StartupProblem>,
) -> Result<(), sqlx::Error> {
    let grants = required_grants();
    // One statement for every role: which of them exist.
    let existing: HashSet<String> = sqlx::query_scalar(
        "SELECT r FROM unnest($1::text[]) AS t(r) WHERE to_regrole(r) IS NOT NULL",
    )
    .bind(roles)
    .fetch_all(pool)
    .await?
    .into_iter()
    .collect();
    let live: Vec<String> = roles
        .iter()
        .filter(|r| existing.contains(*r))
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    // One statement for every (role, schema, privilege) of `grants.toml`.
    let (schema_names, schema_privileges): (Vec<String>, Vec<String>) = grants
        .iter()
        .filter(|g| g.kind == GrantKind::Schema)
        .flat_map(|g| g.privileges.iter().map(|p| (g.name.clone(), p.clone())))
        .unzip();
    let schema_rows: Vec<(String, String, String, bool)> = sqlx::query_as(
        "SELECT r, g.name, g.privilege, has_schema_privilege(r::name, g.name, g.privilege) \
         FROM unnest($1::text[]) AS t(r) \
         CROSS JOIN unnest($2::text[], $3::text[]) AS g(name, privilege)",
    )
    .bind(&live)
    .bind(&schema_names)
    .bind(&schema_privileges)
    .fetch_all(pool)
    .await?;
    let schema_has: HashMap<(String, String, String), bool> = schema_rows
        .into_iter()
        .map(|(r, n, p, has)| ((r, n, p), has))
        .collect();

    // One statement for every (role, table, privilege). By oid from the catalog: a qualified
    // name would need `USAGE` on the schema for the connected role, which has none. A table
    // that is not in the catalog has no row.
    let table_names: Vec<String> = grants
        .iter()
        .filter(|g| g.kind == GrantKind::Table)
        .map(|g| g.name.clone())
        .collect();
    let table_rows: Vec<(String, String, String, bool)> = sqlx::query_as(
        "SELECT r, q.name, p, has_table_privilege(r::name, c.oid, p) \
         FROM unnest($1::text[]) AS t(r) \
         CROSS JOIN unnest($2::text[]) AS q(name) \
         CROSS JOIN unnest($3::text[]) AS pr(p) \
         JOIN pg_class c ON c.relname = split_part(q.name, '.', 2) \
         JOIN pg_namespace n ON n.oid = c.relnamespace AND n.nspname = split_part(q.name, '.', 1)",
    )
    .bind(&live)
    .bind(&table_names)
    .bind(TABLE_PRIVILEGES.as_slice())
    .fetch_all(pool)
    .await?;
    let table_has: HashMap<(String, String, String), bool> = table_rows
        .into_iter()
        .map(|(r, n, p, has)| ((r, n, p), has))
        .collect();

    for role in roles {
        if !existing.contains(role) {
            problems.push(StartupProblem::RoleMissing(role.clone()));
            continue;
        }
        for grant in grants {
            match grant.kind {
                GrantKind::Schema => {
                    for privilege in &grant.privileges {
                        let key = (role.clone(), grant.name.clone(), privilege.clone());
                        if schema_has.get(&key) != Some(&true) {
                            problems.push(StartupProblem::MissingSchemaPrivilege {
                                role: role.clone(),
                                schema: grant.name.clone(),
                                privilege: privilege.clone(),
                            });
                        }
                    }
                }
                GrantKind::Table => {
                    for privilege in TABLE_PRIVILEGES {
                        let listed = grant.privileges.iter().any(|p| p == privilege);
                        let key = (role.clone(), grant.name.clone(), privilege.to_owned());
                        let Some(&has) = table_has.get(&key) else {
                            problems.push(StartupProblem::Database(format!(
                                "table {} does not exist",
                                grant.name
                            )));
                            break;
                        };
                        if listed && !has {
                            problems.push(StartupProblem::MissingTablePrivilege {
                                role: role.clone(),
                                table: grant.name.clone(),
                                privilege: privilege.to_owned(),
                            });
                        } else if has && !listed {
                            tracing::warn!(%role, table = %grant.name, privilege, "extra privilege on an events table");
                        }
                    }
                }
            }
        }
    }
    Ok(())
}
