//! [`check_versions`]: the startup check that the database matches the binary (ADR-0003, plan D6).

use std::fmt;

use sqlx::{AssertSqlSafe, query_as, query_scalar};

use super::plan::MigrationPlan;
use super::spec::MigratorSpec;
use crate::{Db, DbError, Schema, Tx};

/// One reason a crate's migrations do not match the database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VersionProblem {
    /// The crate's history table (or its role) does not exist: its migrations never ran.
    NotMigrated {
        /// The schema.
        schema: String,
        /// The crate.
        crate_name: String,
    },
    /// The schema's role exists but `harness_app` may not switch to it: the migrate step did not
    /// finish granting it.
    RoleNotGranted {
        /// The schema.
        schema: String,
        /// The crate.
        crate_name: String,
    },
    /// The schema exists but its role has no `USAGE` on it: the migrate step did not finish.
    SchemaNotGranted {
        /// The schema.
        schema: String,
        /// The crate.
        crate_name: String,
    },
    /// The schema's role cannot read its history table (`SELECT` was revoked): re-running the
    /// migrate step does not restore a revoked table privilege, so the message names the grant.
    HistoryNotReadable {
        /// The schema.
        schema: String,
        /// The crate.
        crate_name: String,
    },
    /// A plugin with a `[db.plugin_pools]` entry has no login role: the bootstrap did not run.
    PluginRoleMissing {
        /// The plugin.
        plugin: String,
        /// Its login role.
        role: String,
    },
    /// The plugin's login role is not a member of one of its schema roles (as `SET`, no inherit),
    /// so its pool could not switch to it.
    PluginRoleNotGranted {
        /// The plugin.
        plugin: String,
        /// Its login role.
        role: String,
        /// The schema role it should be a member of.
        schema_role: String,
    },
    /// The plugin's login role reaches more than its own schemas: it is a member of a role that is
    /// not one of its schema roles, or `harness_app` is a member of it.
    PluginRoleOverbroad {
        /// The plugin.
        plugin: String,
        /// Its login role.
        role: String,
        /// The other role: the one it is a member of, or `harness_app`.
        other: String,
    },
    /// Migrations the binary embeds are not applied.
    Behind {
        /// The schema.
        schema: String,
        /// The crate.
        crate_name: String,
        /// The versions that are embedded but not applied, ascending.
        missing: Vec<i64>,
    },
    /// A migration was started but did not finish (`success = false`).
    Dirty {
        /// The schema.
        schema: String,
        /// The crate.
        crate_name: String,
        /// The version.
        version: i64,
    },
    /// An applied migration's checksum differs from the embedded file's: the file was edited
    /// after it was applied.
    ChecksumMismatch {
        /// The schema.
        schema: String,
        /// The crate.
        crate_name: String,
        /// The version.
        version: i64,
    },
}

impl fmt::Display for VersionProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotMigrated { schema, crate_name } => write!(
                f,
                "schema `{schema}` (crate `{crate_name}`): not migrated (no history table or role)"
            ),
            Self::RoleNotGranted { schema, crate_name } => write!(
                f,
                "schema `{schema}` (crate `{crate_name}`): role harness_{schema} is not granted to harness_app; run the migrate step (cargo xtask db migrate / wrapt-server migrate) as harness_migrator to grant the role to harness_app"
            ),
            Self::SchemaNotGranted { schema, crate_name } => write!(
                f,
                "schema `{schema}` (crate `{crate_name}`): role harness_{schema} has no USAGE on the schema; re-run the migrate step (cargo xtask db migrate / wrapt-server migrate) as harness_migrator to finish granting it"
            ),
            Self::HistoryNotReadable { schema, crate_name } => write!(
                f,
                "schema `{schema}` (crate `{crate_name}`): role harness_{schema} cannot read {schema}._sqlx_migrations; run GRANT SELECT ON {schema}._sqlx_migrations TO harness_{schema} as harness_migrator (re-running the migrate step does not restore a revoked table privilege)"
            ),
            Self::PluginRoleMissing { plugin, role } => write!(
                f,
                "plugin `{plugin}`: login role {role} does not exist; run the migrate step (cargo xtask db migrate / wrapt-server migrate) as harness_migrator to create it"
            ),
            Self::PluginRoleNotGranted {
                plugin,
                role,
                schema_role,
            } => write!(
                f,
                "plugin `{plugin}`: login role {role} is not a member of {schema_role}; run the migrate step as harness_migrator, or GRANT {schema_role} TO {role} WITH INHERIT FALSE, SET TRUE"
            ),
            Self::PluginRoleOverbroad {
                plugin,
                role,
                other,
            } => write!(
                f,
                "plugin `{plugin}`: login role {role} is tied to {other}, which is not one of the plugin's own schema roles; a plugin role is a member of its own schema roles only and harness_app is not a member of it; REVOKE the membership"
            ),
            Self::Behind {
                schema,
                crate_name,
                missing,
            } => {
                let list = missing
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                write!(
                    f,
                    "schema `{schema}` (crate `{crate_name}`): migrations not applied: {list}"
                )
            }
            Self::Dirty {
                schema,
                crate_name,
                version,
            } => write!(
                f,
                "schema `{schema}` (crate `{crate_name}`): migration {version} did not finish (dirty)"
            ),
            Self::ChecksumMismatch {
                schema,
                crate_name,
                version,
            } => write!(
                f,
                "schema `{schema}` (crate `{crate_name}`): migration {version} was changed after it was applied (checksum mismatch)"
            ),
        }
    }
}

/// Why [`check_versions`] refused.
#[derive(Debug, thiserror::Error)]
pub enum VersionCheckError {
    /// The database does not match the binary. Every problem of every crate is listed.
    #[error(
        "the database does not match this binary's migrations:\n{}\nMigrate first: `cargo xtask db migrate` for a local database, `wrapt-server migrate` in a deployment",
        list(problems)
    )]
    NotReady {
        /// What is wrong, in plan order.
        problems: Vec<VersionProblem>,
    },
    /// The check itself could not run (the database is unreachable, a privilege is missing).
    #[error("could not check the migration versions: {0}")]
    Database(#[from] DbError),
}

fn list(problems: &[VersionProblem]) -> String {
    problems
        .iter()
        .map(|p| format!("  - {p}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Checks that the database has every migration `plan` embeds, as the binary knows them.
///
/// For each crate it reads `<schema>._sqlx_migrations` inside a transaction that runs as that
/// crate's role (so it also proves the role can read its own history), and reports, for all
/// crates together:
///
/// * [`NotMigrated`](VersionProblem::NotMigrated): the history table or the role is missing;
/// * [`RoleNotGranted`](VersionProblem::RoleNotGranted): the role exists but is not granted to
///   `harness_app`;
/// * [`SchemaNotGranted`](VersionProblem::SchemaNotGranted): the role has no `USAGE` on the schema;
/// * [`HistoryNotReadable`](VersionProblem::HistoryNotReadable): the role cannot `SELECT` from its
///   history table;
/// * [`Behind`](VersionProblem::Behind): an embedded version is not applied (this also covers an
///   older-timestamped migration merged after a newer one was applied);
/// * [`Dirty`](VersionProblem::Dirty): an applied row has `success = false`;
/// * [`ChecksumMismatch`](VersionProblem::ChecksumMismatch): an applied checksum differs from the
///   embedded one.
///
/// For each plugin that has a `[db.plugin_pools]` entry, its login role must exist, be a member
/// (`SET`, no inherit) of the schema roles of its schemas in the plan and of nothing else, and
/// `harness_app` must not be a member of it. Plugins without an entry are not checked: nothing
/// logs in as their role, so a database that never enabled them is unchanged.
///
/// Applied versions the binary does not know are fine: an N-1 binary may run against a database
/// an expand migration has already moved on.
///
/// # Errors
/// [`VersionCheckError::NotReady`] with every problem, or [`VersionCheckError::Database`] when the
/// check could not run.
pub async fn check_versions(db: &Db, plan: &MigrationPlan) -> Result<(), VersionCheckError> {
    let mut problems = Vec::new();
    for spec in plan.specs() {
        problems.extend(check_one(db, spec).await?);
    }
    problems.extend(check_plugin_roles(db, plan).await?);
    if problems.is_empty() {
        Ok(())
    } else {
        Err(VersionCheckError::NotReady { problems })
    }
}

async fn check_one(db: &Db, spec: &MigratorSpec) -> Result<Vec<VersionProblem>, VersionCheckError> {
    let schema = spec.schema().name().to_owned();
    let crate_name = spec.crate_name().to_owned();
    let not_migrated = || {
        vec![VersionProblem::NotMigrated {
            schema: schema.clone(),
            crate_name: crate_name.clone(),
        }]
    };

    let mut tx = match Tx::begin_internal(db, spec.schema().clone()).await {
        Ok(tx) => tx,
        // `SET LOCAL ROLE` of a role that does not exist: SQLSTATE 22023.
        Err(DbError::RoleSwitch { error, .. }) if sqlstate(&error).as_deref() == Some("22023") => {
            return Ok(not_migrated());
        }
        // `SET LOCAL ROLE` of a role `harness_app` is not a member of: SQLSTATE 42501.
        Err(DbError::RoleSwitch { error, .. }) if sqlstate(&error).as_deref() == Some("42501") => {
            return Ok(vec![VersionProblem::RoleNotGranted { schema, crate_name }]);
        }
        Err(e) => return Err(e.into()),
    };

    let table = format!("\"{schema}\".\"_sqlx_migrations\"");
    // SQLSTATE 42501 here: the schema exists but the role never got `USAGE` on it.
    let not_granted = || {
        vec![VersionProblem::SchemaNotGranted {
            schema: schema.clone(),
            crate_name: crate_name.clone(),
        }]
    };
    let exists: bool = match query_scalar("SELECT to_regclass($1) IS NOT NULL")
        .bind(&table)
        .fetch_one(&mut *tx)
        .await
    {
        Ok(exists) => exists,
        Err(e) if sqlstate(&e).as_deref() == Some("42501") => return Ok(not_granted()),
        Err(e) => return Err(DbError::from_sqlx(e).into()),
    };
    if !exists {
        return Ok(not_migrated());
    }

    let rows: Vec<(i64, Vec<u8>, bool)> = match query_as(AssertSqlSafe(format!(
        "SELECT version, checksum, success FROM {table} ORDER BY version"
    )))
    .fetch_all(&mut *tx)
    .await
    {
        Ok(rows) => rows,
        // `to_regclass` succeeded above, so `USAGE` is there: the table's `SELECT` is missing.
        Err(e) if sqlstate(&e).as_deref() == Some("42501") => {
            return Ok(vec![VersionProblem::HistoryNotReadable {
                schema,
                crate_name,
            }]);
        }
        Err(e) => return Err(DbError::from_sqlx(e).into()),
    };
    // Read-only; nothing to keep.
    tx.rollback().await?;

    let mut found = Vec::new();
    let mut missing = Vec::new();
    for migration in spec.migrator().iter() {
        match rows.iter().find(|(v, _, _)| *v == migration.version) {
            None => missing.push(migration.version),
            Some((_, _, false)) => {} // reported as dirty below
            Some((v, checksum, true)) => {
                if checksum.as_slice() != migration.checksum.as_ref() {
                    found.push(VersionProblem::ChecksumMismatch {
                        schema: schema.clone(),
                        crate_name: crate_name.clone(),
                        version: *v,
                    });
                }
            }
        }
    }
    if !missing.is_empty() {
        found.insert(
            0,
            VersionProblem::Behind {
                schema: schema.clone(),
                crate_name: crate_name.clone(),
                missing,
            },
        );
    }
    for (version, _, success) in &rows {
        if !success {
            found.push(VersionProblem::Dirty {
                schema: schema.clone(),
                crate_name: crate_name.clone(),
                version: *version,
            });
        }
    }
    Ok(found)
}

/// The plugin-role checks of [`check_versions`], from the catalogs (readable by `harness_app`).
async fn check_plugin_roles(
    db: &Db,
    plan: &MigrationPlan,
) -> Result<Vec<VersionProblem>, VersionCheckError> {
    let owned = plan.plugin_schemas();
    let mut found = Vec::new();
    for (plugin, _) in db.plugin_pools().plugins() {
        let Some(schemas) = owned.get(plugin.as_str()) else {
            continue;
        };
        let role = crate::plugin_role(plugin);
        let fail = |e: sqlx::Error| VersionCheckError::from(DbError::from_sqlx(e));
        let exists: bool =
            query_scalar("SELECT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = $1)")
                .bind(&role)
                .fetch_one(db.pool())
                .await
                .map_err(fail)?;
        if !exists {
            found.push(VersionProblem::PluginRoleMissing {
                plugin: plugin.clone(),
                role,
            });
            continue;
        }
        // The plugin's own schema roles, and the foundation roles its `delegates` entries allow
        // (ADR-0126): the login role holds those and nothing else.
        let schemas: Vec<&Schema> = schemas
            .iter()
            .copied()
            .chain(
                plan.specs()
                    .iter()
                    .map(MigratorSpec::schema)
                    .filter(|s| plan.delegates_of(s).iter().any(|d| d == plugin)),
            )
            .collect();
        let memberships: Vec<(String, bool, bool)> = query_as(
            "SELECT g.rolname::text, m.inherit_option, m.set_option FROM pg_auth_members m \
             JOIN pg_roles g ON g.oid = m.roleid JOIN pg_roles r ON r.oid = m.member \
             WHERE r.rolname = $1 ORDER BY 1",
        )
        .bind(&role)
        .fetch_all(db.pool())
        .await
        .map_err(fail)?;
        for schema in &schemas {
            let schema_role = schema.role();
            if !memberships
                .iter()
                .any(|(g, inherit, set)| *g == schema_role && !inherit && *set)
            {
                found.push(VersionProblem::PluginRoleNotGranted {
                    plugin: plugin.clone(),
                    role: role.clone(),
                    schema_role,
                });
            }
        }
        for (granted, _, _) in &memberships {
            if !schemas.iter().any(|s| s.role() == *granted) {
                found.push(VersionProblem::PluginRoleOverbroad {
                    plugin: plugin.clone(),
                    role: role.clone(),
                    other: granted.clone(),
                });
            }
        }
        let app_member: bool = query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_auth_members m \
             JOIN pg_roles g ON g.oid = m.roleid JOIN pg_roles r ON r.oid = m.member \
             WHERE g.rolname = $1 AND r.rolname = 'harness_app')",
        )
        .bind(&role)
        .fetch_one(db.pool())
        .await
        .map_err(fail)?;
        if app_member {
            found.push(VersionProblem::PluginRoleOverbroad {
                plugin: plugin.clone(),
                role,
                other: "harness_app".to_owned(),
            });
        }
    }
    Ok(found)
}

fn sqlstate(error: &sqlx::Error) -> Option<String> {
    error
        .as_database_error()
        .and_then(sqlx::error::DatabaseError::code)
        .map(std::borrow::Cow::into_owned)
}
