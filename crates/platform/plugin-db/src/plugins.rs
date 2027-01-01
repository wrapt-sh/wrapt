//! Writes down what an installed plugin owns and may use, from its manifest, and gives its roles
//! the few rights they need outside its schema.
//!
//! The caller is the part of the server that installs plugins. Its connection may switch to
//! `harness_migrator`, as the one that runs migrations; the statements belong in the transaction
//! of the installation.

use sqlx::{AssertSqlSafe, PgConnection, query, query_as, query_scalar, raw_sql};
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
    /// The namespaces of external keys it owns; nobody else has a record in them.
    pub namespaces: Vec<String>,
    /// The kinds of link it owns.
    pub link_kinds: Vec<LinkKind>,
    /// The kinds of link of Wrapt itself it may use (`created_from`).
    pub shared_link_kinds: Vec<String>,
    /// The event types of others it may read.
    pub events: Vec<String>,
    /// The kinds of job it owns: `<module>.<verb>`.
    pub jobs: Vec<String>,
    /// The queues it owns: `<module>` or `<module>_<name>`. A queue counts the jobs that run in it,
    /// so a queue of the server or of another plugin is not for its jobs.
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
    /// The name is not one of the plugin's own modules, or belongs to a module that is not.
    #[error("{what} {name:?} does not belong to a module of {plugin:?}")]
    NotOwn {
        /// The kind of name.
        what: &'static str,
        /// The name.
        name: String,
        /// Who asked for it.
        plugin: String,
    },
    /// A link kind to use that is not one of Wrapt's shared ones.
    #[error("{name:?} is not a kind of link that plugins share, so {plugin:?} cannot use it")]
    NotShared {
        /// The kind.
        name: String,
        /// Who asked for it.
        plugin: String,
    },
    /// A database failure.
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// The shared schemas a plugin reaches only through `wrapt_api_v1`.
const SHARED_SCHEMAS: [&str; 4] = ["graph", "events", "audit", "jobs"];

/// The module of the link kinds that Wrapt itself brings, which plugins may share.
const SHARED_KINDS_OF: &str = "graph";

/// Writes the plugin and replaces what it may use. Its prefixes, their key sequences and its kinds
/// of link are created when they are missing. Runs as `harness_migrator` until the transaction of
/// `conn` ends. `core_modules` are the module names compiled into the server, its plugins
/// included: a plugin that has one of them as its id or as a module is refused.
///
/// Everything is checked before the first row is written: a name belongs to a module of the
/// plugin, and nobody has it already.
///
/// # Errors
/// [`RegisterError::Taken`] when a name belongs to another plugin or to a module of the core,
/// [`RegisterError::NotOwn`] when it is for a module that the plugin does not own,
/// [`RegisterError::NotShared`] for a link kind to use that Wrapt does not share, or a database
/// failure.
pub async fn register(
    conn: &mut PgConnection,
    p: &PluginRights,
    core_modules: &[&str],
) -> Result<(), RegisterError> {
    check_modules(p, core_modules)?;
    raw_sql("SET LOCAL ROLE harness_migrator")
        .execute(&mut *conn)
        .await?;
    // One registration at a time: what is checked holds until the rows are there.
    raw_sql("LOCK TABLE wrapt_foundation_v1.plugin_right IN SHARE ROW EXCLUSIVE MODE")
        .execute(&mut *conn)
        .await?;
    let rights = rights_of(p);
    check_owners(conn, p, &rights).await?;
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
    query("DELETE FROM wrapt_foundation_v1.plugin_right WHERE plugin_id = $1")
        .bind(&p.id)
        .execute(&mut *conn)
        .await?;
    for (kind, values) in &rights {
        query(
            "INSERT INTO wrapt_foundation_v1.plugin_right (plugin_id, kind, value) \
             SELECT DISTINCT $1, $2, v FROM unnest($3::text[]) v",
        )
        .bind(&p.id)
        .bind(kind)
        .bind(values)
        .execute(&mut *conn)
        .await?;
    }
    for prefix in &p.prefixes {
        create_prefix(conn, &p.id, prefix).await?;
    }
    for kind in &p.link_kinds {
        create_link_kind(conn, &p.id, kind).await?;
    }
    Ok(())
}

/// The lists of names as `plugin_right` keeps them.
fn rights_of(p: &PluginRights) -> [(&'static str, Vec<String>); 7] {
    [
        ("module", p.modules.clone()),
        (
            "prefix",
            p.prefixes.iter().map(|x| x.prefix.to_string()).collect(),
        ),
        ("namespace", p.namespaces.clone()),
        ("link_kind", p.shared_link_kinds.clone()),
        ("event", p.events.clone()),
        ("job", p.jobs.clone()),
        ("queue", p.queues.clone()),
    ]
}

/// That every name is for a module of the plugin, and no module is one of the server's.
fn check_modules(p: &PluginRights, core_modules: &[&str]) -> Result<(), RegisterError> {
    if let Some(name) = std::iter::once(&p.id)
        .chain(&p.modules)
        .find(|m| core_modules.contains(&m.as_str()))
    {
        return Err(taken("module", name, "wrapt".to_owned(), &p.id));
    }
    let own = |module: &str| p.modules.iter().any(|m| m == module);
    let foreign = p
        .prefixes
        .iter()
        .filter(|x| !own(&x.module))
        .map(|x| ("prefix", x.prefix.to_string()))
        .chain(
            p.link_kinds
                .iter()
                .filter(|k| !own(&k.module))
                .map(|k| ("link kind", k.kind.clone())),
        )
        .chain(
            p.jobs
                .iter()
                .filter(|j| !j.split_once('.').is_some_and(|(module, _)| own(module)))
                .map(|j| ("job", j.clone())),
        )
        .chain(
            p.queues
                .iter()
                .filter(|q| {
                    !p.modules.iter().any(|m| {
                        q.strip_prefix(m.as_str())
                            .is_some_and(|rest| rest.is_empty() || rest.starts_with('_'))
                    })
                })
                .map(|q| ("queue", q.clone())),
        )
        .next();
    match foreign {
        Some((what, name)) => Err(RegisterError::NotOwn {
            what,
            name,
            plugin: p.id.clone(),
        }),
        None => Ok(()),
    }
}

/// That nobody else has one of the names: another plugin, or the server by its prefixes, its link
/// kinds and its records.
async fn check_owners(
    conn: &mut PgConnection,
    p: &PluginRights,
    rights: &[(&'static str, Vec<String>)],
) -> Result<(), RegisterError> {
    for (kind, values) in rights {
        let other: Option<(String, String)> = query_as(
            "SELECT value, plugin_id FROM wrapt_foundation_v1.plugin_right \
             WHERE kind = $1 AND value = ANY($2) AND plugin_id <> $3 \
               AND kind IN ('module', 'prefix', 'namespace', 'job', 'queue') LIMIT 1",
        )
        .bind(kind)
        .bind(values)
        .bind(&p.id)
        .fetch_optional(&mut *conn)
        .await?;
        if let Some((name, owner)) = other {
            return Err(taken(kind, &name, owner, &p.id));
        }
    }
    for prefix in &p.prefixes {
        let owner: Option<String> =
            query_scalar("SELECT module FROM graph.prefix WHERE prefix = $1")
                .bind(prefix.prefix.as_str())
                .fetch_optional(&mut *conn)
                .await?;
        if let Some(owner) = owner.filter(|o| *o != prefix.module) {
            return Err(taken("prefix", prefix.prefix.as_str(), owner, &p.id));
        }
        // The search keeps its documents by kind.
        let owner: Option<String> = query_scalar(
            "SELECT module FROM graph.prefix WHERE entity_type = $1 AND module <> $2 LIMIT 1",
        )
        .bind(&prefix.entity_type)
        .bind(&prefix.module)
        .fetch_optional(&mut *conn)
        .await?;
        if let Some(owner) = owner {
            return Err(taken("record kind", &prefix.entity_type, owner, &p.id));
        }
    }
    for kind in &p.link_kinds {
        if let Some(owner) = owner_of_kind(conn, &kind.kind)
            .await?
            .filter(|o| *o != kind.module)
        {
            return Err(taken("link kind", &kind.kind, owner, &p.id));
        }
    }
    for kind in &p.shared_link_kinds {
        if owner_of_kind(conn, kind).await?.as_deref() != Some(SHARED_KINDS_OF) {
            return Err(RegisterError::NotShared {
                name: kind.clone(),
                plugin: p.id.clone(),
            });
        }
    }
    for namespace in &p.namespaces {
        let owner: Option<String> = query_scalar(
            "SELECT module FROM graph.entity WHERE split_part(external_key, ':', 1) = $1 \
             AND module <> ALL ($2) LIMIT 1",
        )
        .bind(namespace)
        .bind(&p.modules)
        .fetch_optional(&mut *conn)
        .await?;
        if let Some(owner) = owner {
            return Err(taken("namespace", namespace, owner, &p.id));
        }
    }
    Ok(())
}

async fn owner_of_kind(
    conn: &mut PgConnection,
    kind: &str,
) -> Result<Option<String>, RegisterError> {
    Ok(
        query_scalar("SELECT owner_module FROM graph.link_kind WHERE kind = $1")
            .bind(kind)
            .fetch_optional(conn)
            .await?,
    )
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
