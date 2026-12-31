//! Writes down what an installed plugin owns and may use, from its manifest, and gives its roles
//! the few rights they need outside its schema.
//!
//! The caller is the part of the server that installs plugins. Its connection may switch to
//! `harness_migrator`, as the one that runs migrations; the statements belong in the transaction
//! of the installation.

use sqlx::{AssertSqlSafe, PgConnection, query, query_scalar, raw_sql};
use wrapt_core::refs::Prefix;
use wrapt_core::refs::keyseq::{create_sequence_sql, sequence_name};

/// A key prefix a plugin owns (`T`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyPrefix {
    /// The prefix.
    pub prefix: Prefix,
    /// The module its records carry; one of [`PluginRights::modules`].
    pub module: String,
    /// The type of its records.
    pub entity_type: String,
    /// The kinds of parts its records may have.
    pub children: Vec<String>,
    /// Whether a bare `T-205` in a text is a reference.
    pub autodetect: bool,
}

/// A kind of link a plugin owns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkKind {
    /// The kind.
    pub kind: String,
    /// How the source reads it (`blocks`).
    pub label: String,
    /// How the target reads it (`blocked by`).
    pub inverse_label: String,
    /// Whether it has no direction.
    pub symmetric: bool,
    /// The module it belongs to; one of [`PluginRights::modules`].
    pub module: String,
    /// The prefixes allowed at the source; `None` allows every record.
    pub allowed_from: Option<Vec<String>>,
    /// The prefixes allowed at the target; `None` allows every record.
    pub allowed_to: Option<Vec<String>>,
}

/// What one plugin owns and may use.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PluginRights {
    /// The plugin's id.
    pub id: String,
    /// Its database login; `None` for a foundation that is compiled into the server.
    pub login: Option<String>,
    /// Whether its functions run in the transactions of other plugins.
    pub foundation: bool,
    /// The names it owns: its events are `<module>.…`, its records without a key carry one.
    pub modules: Vec<String>,
    /// The key prefixes it owns.
    pub prefixes: Vec<KeyPrefix>,
    /// The namespaces of external keys it owns.
    pub namespaces: Vec<String>,
    /// The kinds of link it owns.
    pub link_kinds: Vec<LinkKind>,
    /// The shared kinds of link it may use (`created_from`).
    pub shared_link_kinds: Vec<String>,
    /// The event types of others it may read.
    pub events: Vec<String>,
    /// The kinds of job it owns.
    pub jobs: Vec<String>,
    /// The queues its jobs may wait in.
    pub queues: Vec<String>,
}

/// Why a plugin could not be registered.
#[derive(Debug, thiserror::Error)]
pub enum RegisterError {
    /// The name belongs to another plugin or to the core.
    #[error("{what} {name:?} belongs to {owner:?}, not to {plugin:?}")]
    Taken {
        /// The kind of name.
        what: &'static str,
        /// The name.
        name: String,
        /// Who has it.
        owner: String,
        /// Who asked for it.
        plugin: String,
    },
    /// A database failure.
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// The shared schemas a plugin reaches only through `wrapt_api_v1`.
const SHARED_SCHEMAS: [&str; 4] = ["graph", "events", "audit", "jobs"];

/// Writes the plugin and replaces what it may use. Its prefixes, their key sequences and its kinds
/// of link are created when they are missing. Runs as `harness_migrator` until the transaction of
/// `conn` ends. `core_modules` are the module names of the server itself: a plugin that asks for
/// one of them is refused.
///
/// # Errors
/// [`RegisterError::Taken`] when a name belongs to another plugin or to a module of the core, or
/// a database failure.
pub async fn register(
    conn: &mut PgConnection,
    p: &PluginRights,
    core_modules: &[&str],
) -> Result<(), RegisterError> {
    if let Some(name) = p
        .modules
        .iter()
        .find(|m| core_modules.contains(&m.as_str()))
    {
        return Err(taken("module", name, "wrapt".to_owned(), &p.id));
    }
    raw_sql("SET LOCAL ROLE harness_migrator")
        .execute(&mut *conn)
        .await?;
    query(
        "INSERT INTO wrapt_foundation_v1.plugin AS p (id, login, foundation) VALUES ($1, $2, $3) \
         ON CONFLICT (id) DO UPDATE SET login = EXCLUDED.login, \
         foundation = EXCLUDED.foundation, updated_at = now()",
    )
    .bind(&p.id)
    .bind(&p.login)
    .bind(p.foundation)
    .execute(&mut *conn)
    .await?;
    write_rights(conn, p).await?;
    for prefix in &p.prefixes {
        create_prefix(conn, &p.id, prefix).await?;
    }
    for kind in &p.link_kinds {
        create_link_kind(conn, &p.id, kind).await?;
    }
    Ok(())
}

async fn write_rights(conn: &mut PgConnection, p: &PluginRights) -> Result<(), RegisterError> {
    let prefixes: Vec<String> = p.prefixes.iter().map(|x| x.prefix.to_string()).collect();
    let rights: [(&'static str, &[String]); 7] = [
        ("module", &p.modules),
        ("prefix", &prefixes),
        ("namespace", &p.namespaces),
        ("link_kind", &p.shared_link_kinds),
        ("event", &p.events),
        ("job", &p.jobs),
        ("queue", &p.queues),
    ];
    query("DELETE FROM wrapt_foundation_v1.plugin_right WHERE plugin_id = $1")
        .bind(&p.id)
        .execute(&mut *conn)
        .await?;
    for (kind, values) in rights {
        for value in values {
            let written = query(
                "INSERT INTO wrapt_foundation_v1.plugin_right (plugin_id, kind, value) \
                 VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
            )
            .bind(&p.id)
            .bind(kind)
            .bind(value)
            .execute(&mut *conn)
            .await?
            .rows_affected();
            if written == 0 {
                let owner: Option<String> = query_scalar(
                    "SELECT plugin_id FROM wrapt_foundation_v1.plugin_right \
                     WHERE kind = $1 AND value = $2 AND plugin_id <> $3 \
                     AND kind IN ('module', 'prefix', 'namespace', 'job')",
                )
                .bind(kind)
                .bind(value)
                .bind(&p.id)
                .fetch_optional(&mut *conn)
                .await?;
                if let Some(owner) = owner {
                    return Err(taken(kind, value, owner, &p.id));
                }
            }
        }
    }
    Ok(())
}

fn taken(what: &'static str, name: &str, owner: String, plugin: &str) -> RegisterError {
    RegisterError::Taken {
        what,
        name: name.to_owned(),
        owner,
        plugin: plugin.to_owned(),
    }
}

async fn create_prefix(
    conn: &mut PgConnection,
    plugin: &str,
    p: &KeyPrefix,
) -> Result<(), RegisterError> {
    let owner: String = query_scalar(
        "INSERT INTO graph.prefix AS p (prefix, module, entity_type, autodetect, children) \
         VALUES ($1, $2, $3, $4, $5) ON CONFLICT (prefix) DO UPDATE SET \
         autodetect = CASE WHEN p.module = EXCLUDED.module THEN EXCLUDED.autodetect ELSE p.autodetect END, \
         children = CASE WHEN p.module = EXCLUDED.module THEN EXCLUDED.children ELSE p.children END \
         RETURNING module",
    )
    .bind(p.prefix.to_string())
    .bind(&p.module)
    .bind(&p.entity_type)
    .bind(p.autodetect)
    .bind(&p.children)
    .fetch_one(&mut *conn)
    .await?;
    if owner != p.module {
        return Err(taken("prefix", p.prefix.as_str(), owner, plugin));
    }
    let exists: bool = query_scalar("SELECT to_regclass($1) IS NOT NULL")
        .bind(sequence_name(p.prefix))
        .fetch_one(&mut *conn)
        .await?;
    if !exists {
        raw_sql(AssertSqlSafe(create_sequence_sql(p.prefix)))
            .execute(conn)
            .await?;
    }
    Ok(())
}

async fn create_link_kind(
    conn: &mut PgConnection,
    plugin: &str,
    k: &LinkKind,
) -> Result<(), RegisterError> {
    let owner: String = query_scalar(
        "INSERT INTO graph.link_kind AS k \
         (kind, label, inverse_label, \"symmetric\", owner_module, allowed_from, allowed_to) \
         VALUES ($1, $2, $3, $4, $5, $6, $7) ON CONFLICT (kind) DO UPDATE SET \
         label = CASE WHEN k.owner_module = EXCLUDED.owner_module THEN EXCLUDED.label ELSE k.label END, \
         inverse_label = CASE WHEN k.owner_module = EXCLUDED.owner_module \
             THEN EXCLUDED.inverse_label ELSE k.inverse_label END, \
         allowed_from = CASE WHEN k.owner_module = EXCLUDED.owner_module \
             THEN EXCLUDED.allowed_from ELSE k.allowed_from END, \
         allowed_to = CASE WHEN k.owner_module = EXCLUDED.owner_module \
             THEN EXCLUDED.allowed_to ELSE k.allowed_to END \
         RETURNING owner_module",
    )
    .bind(&k.kind)
    .bind(&k.label)
    .bind(&k.inverse_label)
    .bind(k.symmetric)
    .bind(&k.module)
    .bind(&k.allowed_from)
    .bind(&k.allowed_to)
    .fetch_one(conn)
    .await?;
    if owner != k.module {
        return Err(taken("link kind", &k.kind, owner, plugin));
    }
    Ok(())
}

/// Gives the two roles of a plugin what they need outside its schema, and nothing else:
///
/// * `login`, the role its program connects with: the functions and views of `wrapt_api_v1`;
/// * `owner`, the role that owns its schema and runs its migrations: `REFERENCES` on the two keys
///   of the core a plugin may point at, `identity."user"(id)` and `projects.project(id)`. No right
///   to read them.
///
/// Rights on the shared tables that either role still has from before are taken away.
///
/// # Errors
/// A database failure.
pub async fn grant_roles(
    conn: &mut PgConnection,
    login: &str,
    owner: &str,
) -> Result<(), RegisterError> {
    let (login, owner) = (quoted(login), quoted(owner));
    let shared = SHARED_SCHEMAS.join(", ");
    raw_sql(AssertSqlSafe(format!(
        "SET LOCAL ROLE harness_migrator; \
         GRANT wrapt_api_user TO {login} WITH INHERIT TRUE, SET FALSE; \
         REVOKE ALL ON ALL TABLES IN SCHEMA {shared} FROM {login}, {owner}; \
         REVOKE ALL ON ALL SEQUENCES IN SCHEMA {shared} FROM {login}, {owner}; \
         REVOKE ALL ON SCHEMA {shared} FROM {login}, {owner}; \
         GRANT USAGE ON SCHEMA identity, projects TO {owner}; \
         GRANT REFERENCES (id) ON identity.\"user\", projects.project TO {owner}"
    )))
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Forgets a plugin and what it may use: after a purge, or when it is removed. Its records, links
/// and audit entries stay. Its key prefixes and kinds of link stay too: an old key never gets a
/// second meaning.
///
/// # Errors
/// A database failure.
pub async fn unregister(conn: &mut PgConnection, id: &str) -> Result<(), RegisterError> {
    query("DELETE FROM wrapt_foundation_v1.plugin_right WHERE plugin_id = $1")
        .bind(id)
        .execute(&mut *conn)
        .await?;
    query("DELETE FROM wrapt_foundation_v1.plugin WHERE id = $1")
        .bind(id)
        .execute(conn)
        .await?;
    Ok(())
}

fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}
