//! Roles, schemas and grants (ADR-0003, plan D4). Every step reads the catalogs first and runs
//! only what is missing, so a repeat run needs no privilege over state that already exists.

use std::sync::OnceLock;
use std::time::Duration;

use sha2::{Digest, Sha256};
use sqlx::{AssertSqlSafe, Connection, PgConnection, query_scalar, raw_sql};

use super::error::MigrateError;
use super::order::Privileges;
use super::plan::MigrationPlan;

/// The SQL text the bootstrap runs. Placeholders (`{schema}`, `{role}`, `{table}`) are replaced
/// with quoted, validated identifiers. [`bootstrap_sql_fingerprint`] hashes this list, so editing
/// any statement changes every test template name.
pub(crate) mod sql {
    pub const MIGRATOR_ROLE: &str = "harness_migrator";
    pub const APP_ROLE: &str = "harness_app";
    /// The group that may call `wrapt_api_v1`, the functions for the shared tables. Every schema
    /// role is a member; a plugin that runs as its own program has no other right on them.
    pub const API_ROLE: &str = "wrapt_api_user";
    /// The group that may call `wrapt_foundation_v1`, where the functions take the plugin they
    /// act for. Only a role that owns the functions of a foundation becomes a member.
    pub const FOUNDATION_ROLE: &str = "wrapt_foundation";

    pub const ROLE_EXISTS: &str = "SELECT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = $1)";
    pub const CAN_CREATE_ROLE: &str =
        "SELECT rolsuper OR rolcreaterole FROM pg_roles WHERE rolname = current_user";
    /// Whether the connected role can `SET ROLE harness_migrator` (a managed-Postgres master user
    /// has `CREATEROLE` but, without a `SET` membership, cannot become the migrator).
    pub const CAN_SET_MIGRATOR: &str = "SELECT rolsuper OR pg_has_role(current_user, 'harness_migrator', 'SET') \
        FROM pg_roles WHERE rolname = current_user";
    pub const CAN_CREATE_IN_DATABASE: &str =
        "SELECT has_database_privilege(current_user, current_database(), 'CREATE')";
    pub const WHO: &str = "SELECT current_user::text, current_database()::text";
    pub const SCHEMA_OWNER: &str =
        "SELECT pg_get_userbyid(nspowner)::text FROM pg_namespace WHERE nspname = $1";
    pub const HAS_USAGE: &str = "SELECT has_schema_privilege($1, $2, 'USAGE')";
    pub const DEFAULT_ACL_COUNT: &str = "SELECT count(DISTINCT a.privilege_type) \
        FROM pg_default_acl d CROSS JOIN LATERAL aclexplode(d.defaclacl) a \
        WHERE d.defaclrole = (SELECT oid FROM pg_roles WHERE rolname = 'harness_migrator') \
        AND d.defaclnamespace = (SELECT oid FROM pg_namespace WHERE nspname = $1) \
        AND d.defaclobjtype::text = $3 \
        AND a.grantee = (SELECT oid FROM pg_roles WHERE rolname = $2) \
        AND a.privilege_type = ANY($4::text[])";
    pub const IS_MEMBER_NO_INHERIT: &str = "SELECT EXISTS (SELECT 1 FROM pg_auth_members m \
        WHERE m.roleid = (SELECT oid FROM pg_roles WHERE rolname = $1) \
        AND m.member = (SELECT oid FROM pg_roles WHERE rolname = 'harness_app') \
        AND NOT m.inherit_option AND m.set_option)";

    /// Whether schema role `$1` is granted to plugin role `$2` as the bootstrap grants it (`SET`,
    /// no inherit).
    pub const IS_PLUGIN_MEMBER_NO_INHERIT: &str = "SELECT EXISTS (SELECT 1 FROM pg_auth_members m \
        WHERE m.roleid = (SELECT oid FROM pg_roles WHERE rolname = $1) \
        AND m.member = (SELECT oid FROM pg_roles WHERE rolname = $2) \
        AND NOT m.inherit_option AND m.set_option)";

    /// Whether role `$2` has the rights of group `$1` without switching to it.
    pub const IS_API_MEMBER: &str = "SELECT EXISTS (SELECT 1 FROM pg_auth_members m \
        WHERE m.roleid = (SELECT oid FROM pg_roles WHERE rolname = $1) \
        AND m.member = (SELECT oid FROM pg_roles WHERE rolname = $2) AND m.inherit_option)";

    pub const CREATE_MIGRATOR: &str = "CREATE ROLE {role} NOLOGIN CREATEROLE";
    pub const CREATE_ROLE: &str = "CREATE ROLE {role} NOLOGIN";
    pub const IS_MIGRATOR: &str = "SELECT current_user = 'harness_migrator'";
    /// A group whose members `harness_migrator` decides, whichever login ran the first bootstrap
    /// of the cluster. The migrator itself uses [`CREATE_ROLE`]: it administers what it makes, and
    /// Postgres refuses to grant that right back to it.
    pub const CREATE_GROUP: &str = "CREATE ROLE {role} NOLOGIN ADMIN harness_migrator";
    pub const CREATE_SCHEMA: &str = "CREATE SCHEMA {schema} AUTHORIZATION harness_migrator";
    pub const GRANT_USAGE: &str = "GRANT USAGE ON SCHEMA {schema} TO {role}";
    pub const DEFAULT_TABLES: &str = "ALTER DEFAULT PRIVILEGES FOR ROLE harness_migrator IN SCHEMA {schema} \
        GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO {role}";
    pub const DEFAULT_SEQUENCES: &str = "ALTER DEFAULT PRIVILEGES FOR ROLE harness_migrator IN SCHEMA {schema} \
        GRANT USAGE, SELECT, UPDATE ON SEQUENCES TO {role}";
    pub const DEFAULT_TABLES_APPEND_ONLY: &str = "ALTER DEFAULT PRIVILEGES FOR ROLE harness_migrator IN SCHEMA {schema} \
        GRANT SELECT, INSERT ON TABLES TO {role}";
    pub const DEFAULT_SEQUENCES_APPEND_ONLY: &str = "ALTER DEFAULT PRIVILEGES FOR ROLE harness_migrator IN SCHEMA {schema} \
        GRANT USAGE, SELECT ON SEQUENCES TO {role}";
    pub const REVOKE_DEFAULT_TABLES_WRITE: &str = "ALTER DEFAULT PRIVILEGES FOR ROLE harness_migrator IN SCHEMA {schema} \
        REVOKE UPDATE, DELETE ON TABLES FROM {role}";
    pub const REVOKE_DEFAULT_SEQUENCES_WRITE: &str = "ALTER DEFAULT PRIVILEGES FOR ROLE harness_migrator IN SCHEMA {schema} \
        REVOKE UPDATE ON SEQUENCES FROM {role}";
    pub const GRANT_MEMBERSHIP: &str = "GRANT {role} TO harness_app WITH INHERIT FALSE, SET TRUE";
    /// As the migrator, who administers the group whoever made it. The two statements are one
    /// implicit transaction, so the connection keeps its role.
    pub const GRANT_API_MEMBERSHIP: &str =
        "SET LOCAL ROLE harness_migrator; GRANT {group} TO {role} WITH INHERIT TRUE, SET FALSE";
    /// Grants schema role `{schema_role}` to plugin login role `{role}` (PL1b-2). The plugin role
    /// is created `NOLOGIN` with no password by [`CREATE_ROLE`]; `harness_app` is never a member
    /// of it.
    pub const GRANT_PLUGIN_MEMBERSHIP: &str =
        "GRANT {schema_role} TO {role} WITH INHERIT FALSE, SET TRUE";
    pub const REVOKE_HISTORY: &str =
        "REVOKE INSERT, UPDATE, DELETE, TRUNCATE ON TABLE {table} FROM {role}";
    pub const SET_LOCK_TIMEOUT: &str = "SET lock_timeout = '5s'";
    /// The session baseline before every migration: the 5 s lock timeout and the server's default
    /// statement timeout. A migration's own `SET` must not leak into the next one.
    pub const BASELINE: &str = "SET lock_timeout = '5s'; RESET statement_timeout";
    pub const EXTENSION_EXISTS: &str =
        "SELECT EXISTS (SELECT 1 FROM pg_extension WHERE extname = $1)";
    pub const CREATE_EXTENSION: &str =
        "CREATE EXTENSION IF NOT EXISTS {extension} WITH SCHEMA public";
    /// Whether a role holds any privilege (an ACL entry or a default privilege) on an object of
    /// the current database. `$1` is the role name.
    pub const ROLE_HOLDS_PRIVILEGES: &str = "SELECT EXISTS (SELECT 1 FROM pg_shdepend d \
        WHERE d.deptype = 'a' AND d.refclassid = 'pg_authid'::regclass \
        AND d.refobjid = (SELECT oid FROM pg_roles WHERE rolname = $1) \
        AND d.dbid = (SELECT oid FROM pg_database WHERE datname = current_database()))";
    pub const DROP_SCHEMA: &str = "DROP SCHEMA {schema} CASCADE";
    /// The objects of the live schemas `$2` on which role `$1` holds an ACL entry in the current
    /// database (the `pg_shdepend` rows [`ROLE_HOLDS_PRIVILEGES`] looks for): schemas, and the
    /// relations `REVOKE ... ON TABLE` or `ON SEQUENCE` takes (a column grant counts as its
    /// table). Per object: kind (`schema`, `table`, `sequence`), schema, name (empty for a
    /// schema), owner, and whether the current role has the owner's privileges, which a `REVOKE`
    /// needs to remove what was granted on the owner's behalf.
    pub const ROLE_GRANTS: &str = "WITH held AS (SELECT d.classid, d.objid FROM pg_shdepend d \
        WHERE d.deptype = 'a' AND d.refclassid = 'pg_authid'::regclass \
        AND d.refobjid = (SELECT oid FROM pg_roles WHERE rolname = $1) \
        AND d.dbid = (SELECT oid FROM pg_database WHERE datname = current_database())) \
        SELECT 'schema'::text AS kind, n.nspname::text AS schema, ''::text AS name, \
            pg_get_userbyid(n.nspowner)::text AS owner, \
            pg_has_role(current_user, n.nspowner, 'USAGE') AS manageable \
        FROM held h JOIN pg_namespace n ON h.classid = 'pg_namespace'::regclass AND n.oid = h.objid \
        WHERE n.nspname = ANY($2::text[]) \
        UNION \
        SELECT CASE c.relkind WHEN 'S' THEN 'sequence' ELSE 'table' END, n.nspname::text, \
            c.relname::text, pg_get_userbyid(c.relowner)::text, \
            pg_has_role(current_user, c.relowner, 'USAGE') \
        FROM held h JOIN pg_class c ON h.classid = 'pg_class'::regclass AND c.oid = h.objid \
        JOIN pg_namespace n ON n.oid = c.relnamespace \
        WHERE n.nspname = ANY($2::text[]) AND c.relkind IN ('r', 'p', 'v', 'm', 'f', 'S') \
        ORDER BY schema, kind, name";
    pub const REVOKE_TABLE: &str = "REVOKE ALL ON TABLE {table} FROM {role}";
    pub const REVOKE_SEQUENCE: &str = "REVOKE ALL ON SEQUENCE {table} FROM {role}";
    pub const REVOKE_SCHEMA: &str = "REVOKE ALL ON SCHEMA {schema} FROM {role}";
    /// The partitions in live schema `$1` that the connected role owns while `harness_migrator`
    /// owns their parent: created at runtime through a DDL pool that did not switch to
    /// `harness_migrator` (the threads sweep did so until 2026-10-27). None when the connected
    /// role is `harness_migrator` itself. Per partition: its name.
    pub const OWN_PARTITIONS: &str = "SELECT c.relname::text FROM pg_class c \
        JOIN pg_namespace n ON n.oid = c.relnamespace \
        JOIN pg_inherits i ON i.inhrelid = c.oid \
        JOIN pg_class p ON p.oid = i.inhparent \
        WHERE c.relispartition AND c.relkind IN ('r', 'p') AND n.nspname = $1 \
        AND c.relowner = (SELECT oid FROM pg_roles WHERE rolname = current_user) \
        AND p.relowner = (SELECT oid FROM pg_roles WHERE rolname = 'harness_migrator') \
        AND c.relowner <> p.relowner \
        ORDER BY 1";
    pub const HAND_OVER: &str = "ALTER TABLE {table} OWNER TO harness_migrator";
    pub const SET_LOCAL_ROLE: &str = "SET LOCAL ROLE harness_migrator";
    pub const GRANT_TABLE: &str = "GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE {table} TO {role}";
    pub const GRANT_TABLE_APPEND_ONLY: &str = "GRANT SELECT, INSERT ON TABLE {table} TO {role}";
    pub const SET_ROLE: &str = "SET ROLE harness_migrator";
    pub const TRY_LOCK: &str = "SELECT pg_try_advisory_lock($1::int4, $2::int4)";
    pub const CLEANUP: &str =
        "SELECT pg_advisory_unlock_all(); RESET ROLE; RESET lock_timeout; RESET statement_timeout";

    /// Every statement above; keep in sync (the fingerprint hashes this list).
    pub const ALL: &[&str] = &[
        ROLE_EXISTS,
        CAN_CREATE_ROLE,
        CAN_SET_MIGRATOR,
        CAN_CREATE_IN_DATABASE,
        WHO,
        SCHEMA_OWNER,
        HAS_USAGE,
        DEFAULT_ACL_COUNT,
        IS_MEMBER_NO_INHERIT,
        IS_PLUGIN_MEMBER_NO_INHERIT,
        API_ROLE,
        FOUNDATION_ROLE,
        IS_API_MEMBER,
        CREATE_MIGRATOR,
        CREATE_ROLE,
        CREATE_GROUP,
        IS_MIGRATOR,
        CREATE_SCHEMA,
        GRANT_USAGE,
        DEFAULT_TABLES,
        DEFAULT_SEQUENCES,
        DEFAULT_TABLES_APPEND_ONLY,
        DEFAULT_SEQUENCES_APPEND_ONLY,
        REVOKE_DEFAULT_TABLES_WRITE,
        REVOKE_DEFAULT_SEQUENCES_WRITE,
        GRANT_MEMBERSHIP,
        GRANT_API_MEMBERSHIP,
        GRANT_PLUGIN_MEMBERSHIP,
        REVOKE_HISTORY,
        SET_LOCK_TIMEOUT,
        BASELINE,
        EXTENSION_EXISTS,
        CREATE_EXTENSION,
        ROLE_HOLDS_PRIVILEGES,
        DROP_SCHEMA,
        ROLE_GRANTS,
        REVOKE_TABLE,
        REVOKE_SEQUENCE,
        REVOKE_SCHEMA,
        OWN_PARTITIONS,
        HAND_OVER,
        SET_LOCAL_ROLE,
        GRANT_TABLE,
        GRANT_TABLE_APPEND_ONLY,
        SET_ROLE,
        TRY_LOCK,
        CLEANUP,
    ];
}

/// The extensions the platform installs into schema `public` (ADR-0003, ADR-0011 D2). Migrations
/// may not run `CREATE EXTENSION`; both are trusted contrib extensions, so a connecting role with
/// `CREATE` on the database can install them.
pub const EXTENSIONS: [&str; 2] = ["pg_trgm", "unaccent"];

const MAX_ATTEMPTS: u32 = 5;

fn fingerprint_of(statements: &[&str]) -> String {
    let mut h = Sha256::new();
    for s in statements {
        h.update((s.len() as u64).to_be_bytes());
        h.update(s.as_bytes());
    }
    h.finalize()
        .iter()
        .fold(String::with_capacity(64), |mut s, b| {
            use std::fmt::Write as _;
            let _ = write!(s, "{b:02x}");
            s
        })
}

/// A SHA-256 (hex) over the bootstrap SQL text itself: every statement template. It is part of
/// [`MigrationPlan::hash`], so changing the bootstrap changes every template database name.
#[must_use]
pub fn bootstrap_sql_fingerprint() -> &'static str {
    static FP: OnceLock<String> = OnceLock::new();
    FP.get_or_init(|| fingerprint_of(sql::ALL)).as_str()
}

/// Quotes an identifier. Callers pass validated schema and role names; quoting is defence in depth.
pub(crate) fn ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn render(template: &str, schema: &str, role: &str, table: &str) -> String {
    template
        .replace("{schema}", &ident(schema))
        .replace("{role}", &ident(role))
        .replace("{table}", table)
}

fn is_retryable(e: &sqlx::Error) -> bool {
    let sqlx::Error::Database(db) = e else {
        return false;
    };
    matches!(db.code().as_deref(), Some("42710" | "23505" | "40P01"))
        || db.message().contains("tuple concurrently updated")
}

fn sqlstate_of(e: &sqlx::Error) -> String {
    e.as_database_error()
        .and_then(sqlx::error::DatabaseError::code)
        .map_or_else(|| "-".to_owned(), std::borrow::Cow::into_owned)
}

pub(crate) async fn backoff(attempt: u32) {
    // Randomised so that racing bootstraps do not retry in lockstep.
    let jitter = std::hash::BuildHasher::hash_one(&std::hash::RandomState::new(), attempt) % 40;
    tokio::time::sleep(Duration::from_millis(25 * u64::from(attempt) + jitter)).await;
}

/// Runs the body, retrying up to 5 times on duplicate object, unique violation, deadlock and
/// "tuple concurrently updated": roles are cluster-wide while advisory locks are per database, so
/// bootstraps on different databases can race (plan D4). The body re-reads the catalog on every
/// attempt. A macro rather than a closure keeps the future `Send` for the compiler.
macro_rules! retry {
    ($conn:ident, $step:expr, $c:ident => $body:block) => {{
        let mut attempt = 1;
        loop {
            let result: Result<_, sqlx::Error> = async {
                let $c = &mut *$conn;
                $body
            }
            .await;
            match result {
                Err(e) if attempt < MAX_ATTEMPTS && is_retryable(&e) => {
                    tracing::warn!(
                        step = %$step,
                        attempt,
                        sqlstate = %sqlstate_of(&e),
                        "bootstrap step hit a retryable conflict; retrying"
                    );
                    backoff(attempt).await;
                    attempt += 1;
                }
                other => break other,
            }
        }
    }};
}

/// One kind of default privilege: the `pg_default_acl` object type, the privileges the role must
/// have, the ones it must not, and the statements that grant and revoke them.
type DefaultKind = (
    &'static str,
    &'static [&'static str],
    &'static [&'static str],
    &'static str,
    &'static str,
);

/// What one catalog-checked step found.
enum Outcome {
    Done,
    Missing(&'static str),
    Foreign(String),
}

fn bootstrap_err(step: impl Into<String>) -> impl FnOnce(sqlx::Error) -> MigrateError {
    let step = step.into();
    move |source| MigrateError::Bootstrap { step, source }
}

async fn exec(conn: &mut PgConnection, statement: String) -> Result<(), sqlx::Error> {
    raw_sql(AssertSqlSafe(statement)).execute(conn).await?;
    Ok(())
}

async fn missing_privilege(
    conn: &mut PgConnection,
    what: &str,
) -> Result<MigrateError, MigrateError> {
    let (role, db): (String, String) = sqlx::query_as(sql::WHO)
        .fetch_one(conn)
        .await
        .map_err(bootstrap_err("reading the connected role"))?;
    let (privilege, remedy) = privilege_and_remedy(what, &role, &db);
    Ok(MigrateError::MissingPrivilege {
        privilege,
        role,
        remedy,
    })
}

/// The privilege the bootstrap lacks, as the error names it, and the statement that grants it
/// (identifiers quoted as the bootstrap quotes them).
fn privilege_and_remedy(what: &str, role: &str, db: &str) -> (String, String) {
    match what {
        "CREATEROLE" => (
            "CREATEROLE".to_owned(),
            format!("ALTER ROLE {} CREATEROLE", ident(role)),
        ),
        "SET ROLE" => (
            "SET ROLE harness_migrator".to_owned(),
            format!(
                "GRANT {} TO {} WITH SET TRUE",
                sql::MIGRATOR_ROLE,
                ident(role)
            ),
        ),
        _ => (
            format!("CREATE on database {}", ident(db)),
            format!("GRANT CREATE ON DATABASE {} TO {}", ident(db), ident(role)),
        ),
    }
}

async fn ensure_role(
    conn: &mut PgConnection,
    role: &str,
    create: &'static str,
) -> Result<(), MigrateError> {
    let outcome = retry!(conn, format!("creating role {role}"), c => {
        let exists: bool = query_scalar(sql::ROLE_EXISTS).bind(role).fetch_one(&mut *c).await?;
        if exists {
            return Ok(Outcome::Done);
        }
        let allowed: bool = query_scalar(sql::CAN_CREATE_ROLE).fetch_one(&mut *c).await?;
        if !allowed {
            return Ok(Outcome::Missing("CREATEROLE"));
        }
        exec(c, render(create, "", role, "")).await?;
        Ok(Outcome::Done)
    })
    .map_err(bootstrap_err(format!("creating role {role}")))?;
    finish(conn, outcome).await
}

async fn ensure_extension(conn: &mut PgConnection, extension: &str) -> Result<(), MigrateError> {
    let step = format!("installing extension {extension}");
    let outcome = retry!(conn, step, c => {
        let exists: bool = query_scalar(sql::EXTENSION_EXISTS)
            .bind(extension)
            .fetch_one(&mut *c)
            .await?;
        if exists {
            return Ok(Outcome::Done);
        }
        let allowed: bool = query_scalar(sql::CAN_CREATE_IN_DATABASE)
            .fetch_one(&mut *c)
            .await?;
        if !allowed {
            return Ok(Outcome::Missing("CREATE"));
        }
        let statement = sql::CREATE_EXTENSION.replace("{extension}", &ident(extension));
        exec(c, statement).await?;
        Ok(Outcome::Done)
    })
    .map_err(bootstrap_err(step))?;
    finish(conn, outcome).await
}

async fn finish(conn: &mut PgConnection, outcome: Outcome) -> Result<(), MigrateError> {
    match outcome {
        Outcome::Done => Ok(()),
        Outcome::Missing(what) => Err(missing_privilege(conn, what).await?),
        Outcome::Foreign(_) => Ok(()),
    }
}

/// Creates what the plan's schemas need. See plan D4.
pub(crate) async fn bootstrap(
    conn: &mut PgConnection,
    plan: &MigrationPlan,
) -> Result<(), MigrateError> {
    ensure_base(conn).await?;
    for spec in plan.specs() {
        let schema = spec.schema().name();
        let role = spec.schema().role();
        ensure_role(conn, &role, sql::CREATE_ROLE).await?;

        ensure_schema(conn, schema, spec.crate_name()).await?;

        retry!(conn, format!("granting usage on {schema}"), c => {
            let usage: bool = sqlx::query_scalar(sql::HAS_USAGE)
                .bind(&role)
                .bind(schema)
                .fetch_one(&mut *c)
                .await?;
            if !usage {
                exec(c, render(sql::GRANT_USAGE, schema, &role, "")).await?;
            }
            Ok(())
        })
        .map_err(bootstrap_err(format!("granting usage on {schema}")))?;

        // (object type, privileges the role must have, privileges it must not have, grant, revoke)
        let append_only = plan.privileges(spec.schema()) == Privileges::AppendOnly;
        let kinds: [DefaultKind; 2] = if append_only {
            [
                (
                    "r",
                    &["SELECT", "INSERT"],
                    &["UPDATE", "DELETE"],
                    sql::DEFAULT_TABLES_APPEND_ONLY,
                    sql::REVOKE_DEFAULT_TABLES_WRITE,
                ),
                (
                    "S",
                    &["USAGE", "SELECT"],
                    &["UPDATE"],
                    sql::DEFAULT_SEQUENCES_APPEND_ONLY,
                    sql::REVOKE_DEFAULT_SEQUENCES_WRITE,
                ),
            ]
        } else {
            [
                (
                    "r",
                    &["SELECT", "INSERT", "UPDATE", "DELETE"],
                    &[],
                    sql::DEFAULT_TABLES,
                    "",
                ),
                (
                    "S",
                    &["USAGE", "SELECT", "UPDATE"],
                    &[],
                    sql::DEFAULT_SEQUENCES,
                    "",
                ),
            ]
        };
        for (objtype, privileges, forbidden, grant, revoke) in kinds {
            retry!(conn, format!("default privileges for {schema}"), c => {
                let have: i64 = sqlx::query_scalar(sql::DEFAULT_ACL_COUNT)
                    .bind(schema)
                    .bind(&role)
                    .bind(objtype)
                    .bind(privileges)
                    .fetch_one(&mut *c)
                    .await?;
                if usize::try_from(have).ok() != Some(privileges.len()) {
                    exec(c, render(grant, schema, &role, "")).await?;
                }
                if !forbidden.is_empty() {
                    let extra: i64 = sqlx::query_scalar(sql::DEFAULT_ACL_COUNT)
                        .bind(schema)
                        .bind(&role)
                        .bind(objtype)
                        .bind(forbidden)
                        .fetch_one(&mut *c)
                        .await?;
                    if extra > 0 {
                        exec(c, render(revoke, schema, &role, "")).await?;
                    }
                }
                Ok(())
            })
            .map_err(bootstrap_err(format!("default privileges for {schema}")))?;
        }

        ensure_membership(conn, schema, &role).await?;
        ensure_plugin_role(conn, plan, spec, schema, &role).await?;
    }
    // A schema of functions has no role: its migrations grant each function to who may call it.
    for (schema, crate_name) in plan.api_schemas() {
        ensure_schema(conn, schema.name(), crate_name).await?;
    }
    Ok(())
}

/// Creates `schema`, owned by `harness_migrator`, when it is missing.
async fn ensure_schema(
    conn: &mut PgConnection,
    schema: &str,
    crate_name: &str,
) -> Result<(), MigrateError> {
    let outcome = retry!(conn, format!("creating schema {schema}"), c => {
        let owner: Option<String> = query_scalar(sql::SCHEMA_OWNER)
            .bind(schema)
            .fetch_optional(&mut *c)
            .await?;
        match owner {
            Some(o) if o == sql::MIGRATOR_ROLE => Ok(Outcome::Done),
            Some(o) => Ok(Outcome::Foreign(o)),
            None => {
                let allowed: bool = query_scalar(sql::CAN_CREATE_IN_DATABASE)
                    .fetch_one(&mut *c)
                    .await?;
                if !allowed {
                    return Ok(Outcome::Missing("CREATE"));
                }
                exec(c, sql::CREATE_SCHEMA.replace("{schema}", &ident(schema))).await?;
                Ok(Outcome::Done)
            }
        }
    })
    .map_err(bootstrap_err(format!("creating schema {schema}")))?;
    if let Outcome::Foreign(owner) = outcome {
        return Err(MigrateError::ForeignSchema {
            schema: schema.to_owned(),
            crate_name: crate_name.to_owned(),
            owner,
        });
    }
    finish(conn, outcome).await
}

/// The schema role is a member of `harness_app` (as `SET`, no inherit) and may call `wrapt_api_v1`.
async fn ensure_membership(
    conn: &mut PgConnection,
    schema: &str,
    role: &str,
) -> Result<(), MigrateError> {
    retry!(conn, format!("granting {role} to harness_app"), c => {
        let member: bool = query_scalar(sql::IS_MEMBER_NO_INHERIT)
            .bind(role)
            .fetch_one(&mut *c)
            .await?;
        if !member {
            exec(c, render(sql::GRANT_MEMBERSHIP, schema, role, "")).await?;
        }
        Ok(())
    })
    .map_err(bootstrap_err(format!("granting {role} to harness_app")))?;
    let step = format!("granting {} to {role}", sql::API_ROLE);
    retry!(conn, step, c => {
        let member: bool = query_scalar(sql::IS_API_MEMBER)
            .bind(sql::API_ROLE)
            .bind(role)
            .fetch_one(&mut *c)
            .await?;
        if !member {
            let statement = render(sql::GRANT_API_MEMBERSHIP, schema, role, "")
                .replace("{group}", &ident(sql::API_ROLE));
            exec(c, statement).await?;
        }
        Ok(())
    })
    .map_err(bootstrap_err(step))
}

/// The plugin's login role (PL1b-2): NOLOGIN, no password, a member of the schema roles of its own
/// schemas and of nothing else. `harness_app` is not a member of it.
///
/// A foundation's schema (ADR-0126) is also granted to the login role of each plugin in its
/// `delegates`, which is created here too (a plugin that owns no schema in this plan still gets
/// its role): `SET TRUE, INHERIT FALSE`, so the plugin's pool can switch into the foundation's
/// role inside a delegated scope but holds no privilege on the foundation's tables itself.
async fn ensure_plugin_role(
    conn: &mut PgConnection,
    plan: &MigrationPlan,
    spec: &super::spec::MigratorSpec,
    schema: &str,
    role: &str,
) -> Result<(), MigrateError> {
    let owner = plan.plugin_of(spec.schema());
    let delegates = plan.delegates_of(spec.schema());
    for plugin in owner
        .into_iter()
        .chain(delegates.iter().map(String::as_str))
    {
        grant_to_plugin(conn, plugin, schema, role).await?;
    }
    Ok(())
}

/// Creates plugin `plugin`'s login role if missing and grants it schema role `role`.
async fn grant_to_plugin(
    conn: &mut PgConnection,
    plugin: &str,
    schema: &str,
    role: &str,
) -> Result<(), MigrateError> {
    let plugin_role = crate::plugin_role(plugin);
    ensure_role(conn, &plugin_role, sql::CREATE_ROLE).await?;
    let step = format!("granting {role} to {plugin_role}");
    retry!(conn, step, c => {
        let member: bool = query_scalar(sql::IS_PLUGIN_MEMBER_NO_INHERIT)
            .bind(role)
            .bind(&plugin_role)
            .fetch_one(&mut *c)
            .await?;
        if !member {
            let statement = render(sql::GRANT_PLUGIN_MEMBERSHIP, schema, &plugin_role, "")
                .replace("{schema_role}", &ident(role));
            exec(c, statement).await?;
        }
        Ok(())
    })
    .map_err(bootstrap_err(step))
}

/// The cluster-wide part of the bootstrap: the migrator and app roles and the extensions.
async fn ensure_base(conn: &mut PgConnection) -> Result<(), MigrateError> {
    ensure_role(conn, sql::MIGRATOR_ROLE, sql::CREATE_MIGRATOR).await?;
    // The run switches to harness_migrator right after the bootstrap. A role that may create
    // roles but not become the migrator would otherwise create roles and schemas and then fail
    // with a generic error.
    let can_set: bool = query_scalar(sql::CAN_SET_MIGRATOR)
        .fetch_one(&mut *conn)
        .await
        .map_err(bootstrap_err("checking SET ROLE harness_migrator"))?;
    if !can_set {
        return Err(missing_privilege(conn, "SET ROLE").await?);
    }
    ensure_role(conn, sql::APP_ROLE, sql::CREATE_ROLE).await?;
    // On a server of one's own the migrator runs the bootstrap itself.
    let by_migrator: bool = query_scalar(sql::IS_MIGRATOR)
        .fetch_one(&mut *conn)
        .await
        .map_err(bootstrap_err("checking who runs the bootstrap"))?;
    let create_group = if by_migrator {
        sql::CREATE_ROLE
    } else {
        sql::CREATE_GROUP
    };
    for group in [sql::API_ROLE, sql::FOUNDATION_ROLE] {
        ensure_role(conn, group, create_group).await?;
    }
    for extension in EXTENSIONS {
        ensure_extension(conn, extension).await?;
    }
    Ok(())
}

/// Creates the roles and extensions a restore needs and **no schema** (OV4f, plan D6 step 4): the
/// migrator and app roles, every schema role of the plan with its membership of `harness_app`, the
/// plugin login roles, and the extensions in `public`. The dumped schemas stay absent until
/// `pg_restore` creates them; the normal bootstrap then finds them and applies the grants and
/// default privileges it applies to any existing schema.
pub(crate) async fn prepare_roles(
    conn: &mut PgConnection,
    plan: &MigrationPlan,
) -> Result<(), MigrateError> {
    ensure_base(conn).await?;
    for spec in plan.specs() {
        let schema = spec.schema().name();
        let role = spec.schema().role();
        ensure_role(conn, &role, sql::CREATE_ROLE).await?;
        ensure_membership(conn, schema, &role).await?;
        ensure_plugin_role(conn, plan, spec, schema, &role).await?;
    }
    Ok(())
}

/// Hands one partition to `harness_migrator` in one transaction: `ALTER TABLE ... OWNER TO` as
/// the connected role (its owner), then, as `harness_migrator`, the grant the schema's default
/// privileges would have given the schema role had `harness_migrator` created it.
async fn hand_over(conn: &mut PgConnection, table: &str, grant: &str) -> Result<(), sqlx::Error> {
    let mut tx = conn.begin().await?;
    exec(&mut tx, render(sql::HAND_OVER, "", "", table)).await?;
    exec(&mut tx, sql::SET_LOCAL_ROLE.to_owned()).await?;
    exec(&mut tx, grant.to_owned()).await?;
    tx.commit().await
}

/// Hands to `harness_migrator` every partition of the plan's live schemas that the connected role
/// owns while `harness_migrator` owns its parent ([`sql::OWN_PARTITIONS`]). Such a partition was
/// created at runtime through a DDL pool (whose login role is the migrate step's) without
/// switching to `harness_migrator`; `harness_migrator` holds no privilege on it, so later
/// migrations and grants on it would fail. Runs as the connected role after the bootstrap, since
/// only a table's owner may give it away; a migration file cannot, as it runs as
/// `harness_migrator`. The schema role then gets the table privileges of the schema's default
/// privileges (`SELECT, INSERT, UPDATE, DELETE`, or `SELECT, INSERT` for an append-only schema).
/// A partition another role owns is left alone. A partition that is locked past the run's
/// `lock_timeout` (55P03), or that PostgreSQL refuses to hand over (42501), keeps its owner with a
/// warning naming it and the statement to run by hand, and the next run tries again; one dropped
/// meanwhile (42P01) is skipped. Returns the partitions handed over, as `schema.name`.
pub(crate) async fn adopt_partitions(
    conn: &mut PgConnection,
    plan: &MigrationPlan,
) -> Result<Vec<String>, MigrateError> {
    let mut adopted = Vec::new();
    for spec in plan.specs() {
        let schema = spec.schema().name();
        let role = spec.schema().role();
        let names: Vec<String> = query_scalar(sql::OWN_PARTITIONS)
            .bind(schema)
            .fetch_all(&mut *conn)
            .await
            .map_err(bootstrap_err(format!("reading the partitions of {schema}")))?;
        let template = if plan.privileges(spec.schema()) == Privileges::AppendOnly {
            sql::GRANT_TABLE_APPEND_ONLY
        } else {
            sql::GRANT_TABLE
        };
        for name in names {
            let table = format!("{}.{}", ident(schema), ident(&name));
            let grant = render(template, schema, &role, &table);
            match hand_over(conn, &table, &grant).await {
                Ok(()) => adopted.push(format!("{schema}.{name}")),
                Err(e) => match sqlstate_of(&e).as_str() {
                    "42P01" => {}
                    sqlstate @ ("55P03" | "42501") => tracing::warn!(
                        partition = %format!("{schema}.{name}"),
                        sqlstate,
                        remedy = %format!("{}; {grant}", render(sql::HAND_OVER, "", "", &table)),
                        "a partition the migrate step's login role created was not handed to harness_migrator; the next run tries again"
                    ),
                    _ => {
                        return Err(MigrateError::Bootstrap {
                            step: format!("handing partition {schema}.{name} to harness_migrator"),
                            source: e,
                        });
                    }
                },
            }
        }
    }
    if !adopted.is_empty() {
        tracing::info!(partitions = ?adopted, "partitions handed to harness_migrator");
    }
    Ok(adopted)
}

async fn role_holds_privileges(conn: &mut PgConnection, role: &str) -> Result<bool, sqlx::Error> {
    query_scalar(sql::ROLE_HOLDS_PRIVILEGES)
        .bind(role)
        .fetch_one(conn)
        .await
}

/// One object of a live schema on which a retired schema's role holds privileges
/// ([`sql::ROLE_GRANTS`]).
struct Grant {
    kind: String,
    schema: String,
    name: String,
    owner: String,
    /// Whether `harness_migrator` has the owner's privileges, so its `REVOKE` takes effect.
    manageable: bool,
}

impl Grant {
    /// The object as the warning names it: `schema` or `schema.name`.
    fn object(&self) -> String {
        if self.kind == "schema" {
            self.schema.clone()
        } else {
            format!("{}.{}", self.schema, self.name)
        }
    }

    /// The statement that revokes everything `role` holds on the object.
    fn revoke(&self, role: &str) -> String {
        let template = match self.kind.as_str() {
            "schema" => sql::REVOKE_SCHEMA,
            "sequence" => sql::REVOKE_SEQUENCE,
            _ => sql::REVOKE_TABLE,
        };
        let table = format!("{}.{}", ident(&self.schema), ident(&self.name));
        render(template, &self.schema, role, &table)
    }
}

/// Revokes everything `role` holds on one object. An object harness_migrator cannot manage (its
/// owner is a role whose privileges harness_migrator lacks, or PostgreSQL refuses the `REVOKE`
/// for lack of privilege) keeps the grant, with a warning that names it: a grant on an object the
/// migrator does not manage never fails the run. An object dropped since it was read has nothing
/// left to revoke.
async fn revoke_grant(
    conn: &mut PgConnection,
    retired: &str,
    role: &str,
    grant: &Grant,
) -> Result<(), sqlx::Error> {
    let statement = grant.revoke(role);
    if grant.manageable {
        match exec(conn, statement.clone()).await {
            Ok(()) => return Ok(()),
            Err(e) => match sqlstate_of(&e).as_str() {
                // undefined_table, invalid_schema_name: dropped meanwhile.
                "42P01" | "3F000" => return Ok(()),
                // insufficient_privilege: warned below.
                "42501" => {}
                _ => return Err(e),
            },
        }
    }
    tracing::warn!(
        role = %role,
        schema = %retired,
        object = %grant.object(),
        kind = %grant.kind,
        owner = %grant.owner,
        remedy = %statement,
        "the role of a retired schema holds privileges on an object harness_migrator cannot manage; left in place, revoke them by hand"
    );
    Ok(())
}

/// Retires the plan's retired schemas (ADR-0003, "Retiring a schema"). Runs as `harness_migrator`
/// after the bootstrap. For each retired schema `S` with role `wrapt_S`: drops `S` when it
/// exists (only when `harness_migrator` owns it), then, when the role still holds privileges in
/// this database, revokes them object by object on the live schemas of the plan (never with a
/// schema-wide `REVOKE ... ON ALL TABLES IN SCHEMA`, which fails on any table harness_migrator
/// holds no privilege on). The role itself stays: roles are cluster-wide. Returns the schemas that
/// were dropped.
pub(crate) async fn retire(
    conn: &mut PgConnection,
    plan: &MigrationPlan,
) -> Result<Vec<String>, MigrateError> {
    let mut dropped = Vec::new();
    for retired in plan.retired() {
        let schema = retired.schema.name();
        let role = retired.schema.role();
        let fail = |step: &'static str| {
            let schema = schema.to_owned();
            move |source| MigrateError::Retire {
                schema,
                step,
                source,
            }
        };
        let owner: Option<String> = query_scalar(sql::SCHEMA_OWNER)
            .bind(schema)
            .fetch_optional(&mut *conn)
            .await
            .map_err(fail("reading the schema owner"))?;
        if let Some(owner) = owner {
            if owner != sql::MIGRATOR_ROLE {
                return Err(MigrateError::ForeignRetiredSchema {
                    schema: schema.to_owned(),
                    owner,
                });
            }
            exec(conn, render(sql::DROP_SCHEMA, schema, &role, ""))
                .await
                .map_err(fail("dropping the schema"))?;
            dropped.push(schema.to_owned());
        }
        if !role_holds_privileges(conn, &role)
            .await
            .map_err(fail("reading the role's privileges"))?
        {
            continue;
        }
        let live: Vec<&str> = plan.specs().iter().map(|s| s.schema().name()).collect();
        let grants: Vec<(String, String, String, String, bool)> = sqlx::query_as(sql::ROLE_GRANTS)
            .bind(&role)
            .bind(&live)
            .fetch_all(&mut *conn)
            .await
            .map_err(fail("reading the role's grants"))?;
        for (kind, on, name, owner, manageable) in grants {
            let grant = Grant {
                kind,
                schema: on,
                name,
                owner,
                manageable,
            };
            revoke_grant(conn, schema, &role, &grant)
                .await
                .map_err(fail("revoking the role's privileges"))?;
        }
        if role_holds_privileges(conn, &role)
            .await
            .map_err(fail("reading the role's privileges"))?
        {
            tracing::warn!(
                role = %role,
                schema = %schema,
                "the role of a retired schema still holds privileges on objects outside the plan's schemas or on objects harness_migrator cannot manage; revoke them by hand"
            );
        }
    }
    Ok(dropped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_is_stable_sha256_hex() {
        let fp = bootstrap_sql_fingerprint();
        assert_eq!(fp.len(), 64);
        assert!(fp.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(fp, bootstrap_sql_fingerprint());
    }

    #[test]
    fn fingerprint_covers_the_statement_text() {
        assert_eq!(fingerprint_of(sql::ALL), bootstrap_sql_fingerprint());
        let mut changed: Vec<&str> = sql::ALL.to_vec();
        changed[0] = "SELECT 1";
        assert_ne!(fingerprint_of(&changed), bootstrap_sql_fingerprint());
        // boundaries matter: moving text between statements changes the digest
        assert_ne!(fingerprint_of(&["ab", "c"]), fingerprint_of(&["a", "bc"]));
    }

    #[test]
    fn the_fingerprint_covers_the_append_only_statements() {
        for statement in [
            sql::DEFAULT_TABLES_APPEND_ONLY,
            sql::DEFAULT_SEQUENCES_APPEND_ONLY,
            sql::REVOKE_DEFAULT_TABLES_WRITE,
            sql::REVOKE_DEFAULT_SEQUENCES_WRITE,
        ] {
            assert!(sql::ALL.contains(&statement), "{statement}");
        }
    }

    #[test]
    fn identifiers_are_quoted() {
        assert_eq!(ident("harness_tasks"), "\"harness_tasks\"");
        assert_eq!(ident("a\"b"), "\"a\"\"b\"");
        assert_eq!(
            render(sql::GRANT_USAGE, "tasks", "harness_tasks", ""),
            "GRANT USAGE ON SCHEMA \"tasks\" TO \"harness_tasks\""
        );
    }

    #[test]
    fn a_retired_role_is_revoked_on_one_quoted_object_at_a_time() {
        let grant = |kind: &str, name: &str| Grant {
            kind: kind.to_owned(),
            schema: "events".to_owned(),
            name: name.to_owned(),
            owner: "harness_migrator".to_owned(),
            manageable: true,
        };
        let role = "harness_fx_gone";
        assert_eq!(
            grant("table", "outbox").revoke(role),
            "REVOKE ALL ON TABLE \"events\".\"outbox\" FROM \"harness_fx_gone\""
        );
        assert_eq!(
            grant("sequence", "key_seq").revoke(role),
            "REVOKE ALL ON SEQUENCE \"events\".\"key_seq\" FROM \"harness_fx_gone\""
        );
        assert_eq!(
            grant("schema", "").revoke(role),
            "REVOKE ALL ON SCHEMA \"events\" FROM \"harness_fx_gone\""
        );
        // A catalog name is quoted, never expanded as a placeholder.
        assert_eq!(
            grant("table", "a\"b {role}").revoke(role),
            "REVOKE ALL ON TABLE \"events\".\"a\"\"b {role}\" FROM \"harness_fx_gone\""
        );
        assert_eq!(grant("table", "outbox").object(), "events.outbox");
        assert_eq!(grant("schema", "").object(), "events");
        for statement in [
            sql::ROLE_GRANTS,
            sql::REVOKE_TABLE,
            sql::REVOKE_SEQUENCE,
            sql::REVOKE_SCHEMA,
        ] {
            assert!(sql::ALL.contains(&statement), "{statement}");
        }
    }

    #[test]
    fn a_partition_is_handed_over_by_its_quoted_name() {
        let table = format!("{}.{}", ident("threads"), ident("event_p202610"));
        assert_eq!(
            render(sql::HAND_OVER, "", "", &table),
            "ALTER TABLE \"threads\".\"event_p202610\" OWNER TO harness_migrator"
        );
        assert_eq!(
            render(sql::GRANT_TABLE, "threads", "harness_threads", &table),
            "GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE \"threads\".\"event_p202610\" \
             TO \"harness_threads\""
        );
        assert_eq!(
            render(sql::GRANT_TABLE_APPEND_ONLY, "audit", "harness_audit", "x"),
            "GRANT SELECT, INSERT ON TABLE x TO \"harness_audit\""
        );
        for statement in [
            sql::OWN_PARTITIONS,
            sql::HAND_OVER,
            sql::SET_LOCAL_ROLE,
            sql::GRANT_TABLE,
            sql::GRANT_TABLE_APPEND_ONLY,
        ] {
            assert!(sql::ALL.contains(&statement), "{statement}");
        }
    }

    #[test]
    fn each_missing_privilege_has_its_remedy() {
        assert_eq!(
            privilege_and_remedy("CREATEROLE", "ops", "harness"),
            (
                "CREATEROLE".to_owned(),
                "ALTER ROLE \"ops\" CREATEROLE".to_owned()
            )
        );
        assert_eq!(
            privilege_and_remedy("CREATE", "ops", "harness"),
            (
                "CREATE on database \"harness\"".to_owned(),
                "GRANT CREATE ON DATABASE \"harness\" TO \"ops\"".to_owned()
            )
        );
        assert_eq!(
            privilege_and_remedy("SET ROLE", "o\"ps", "harness"),
            (
                "SET ROLE harness_migrator".to_owned(),
                "GRANT harness_migrator TO \"o\"\"ps\" WITH SET TRUE".to_owned()
            )
        );
    }
}
