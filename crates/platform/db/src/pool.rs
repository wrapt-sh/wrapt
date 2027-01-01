//! [`Db`]: the connection pool and its default statement timeout (plan D12, D15).

use std::collections::BTreeMap;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{PgPool, Row, raw_sql};

use crate::config::{DbConfig, ProcessKind};
use crate::migrate::MigrationOrder;
use crate::plugin::{plugin_role, schemas_by_plugin};
use crate::{DbError, Schema};

/// The release check [`Db::pool_options`] runs when a connection returns to the pool. Exported so
/// tests that count statements can recognise and ignore it.
pub const RELEASE_CHECK_SQL: &str = "SELECT statement_timestamp() = transaction_timestamp()";

/// A pool of Postgres connections plus the default statement timeout of transactions begun on it.
///
/// Cloning is cheap (the pool is shared). A `Db` connects as the application role; every
/// transaction switches to a schema's role with [`Tx::begin`](crate::Tx::begin).
#[derive(Debug, Clone)]
pub struct Db {
    pool: PgPool,
    /// Where `LISTEN` connections come from; the main pool for [`Db::from_pool`].
    listener_pool: PgPool,
    statement_timeout: Duration,
    plugin_pools: Arc<PluginPools>,
    /// The role of every transaction, whatever schema it names (see [`Db::only_as`]).
    only_role: Option<Schema>,
}

/// The pools of plugins that have an entry in `[db.plugin_pools]`. Empty by default.
#[derive(Debug, Default)]
pub(crate) struct PluginPools {
    /// The pool of each schema of a plugin with an entry, by schema name.
    by_schema: BTreeMap<String, PgPool>,
    /// The plugins with an entry, with their schemas (the start-up check reads them).
    plugins: Vec<(String, Vec<Schema>)>,
}

/// The smallest `max_connections` a plugin's own pool may have, by plugin id. Mail's send keeps
/// the purge fence's hold on one connection across the Gmail call and commits its claim on a
/// second one, so a pool of one would starve it (ADR-0110 section 11).
const PLUGIN_POOL_MINIMUMS: &[(&str, u32)] = &[("mail", 2)];

impl PluginPools {
    pub(crate) fn plugins(&self) -> &[(String, Vec<Schema>)] {
        &self.plugins
    }

    /// Lazy pools for the entries of `cfg`; `order` says which schemas a plugin owns.
    fn build(cfg: &DbConfig, order: &MigrationOrder) -> Result<Self, DbError> {
        let mut pools = Self::default();
        let owned = schemas_by_plugin(order);
        for (plugin, entry) in &cfg.plugin_pools {
            if PLUGIN_POOL_MINIMUMS
                .iter()
                .any(|(id, min)| id == plugin && entry.max_connections < *min)
            {
                return Err(DbError::Config {
                    reason: "a [db.plugin_pools.mail] entry needs max_connections of at least 2 (a send holds one connection and claims on another)",
                });
            }
            let Some(schemas) = owned.get(plugin) else {
                return Err(DbError::Config {
                    reason: "a [db.plugin_pools] entry names a plugin that owns no schema in migrators.toml",
                });
            };
            let options =
                PgConnectOptions::from_str(entry.url.expose()).map_err(|_| DbError::Config {
                    reason: "a [db.plugin_pools] URL cannot be parsed",
                })?;
            // The URL must log in as the plugin's own role: the start-up check reads that role's
            // memberships, and the shared application login must never serve a plugin pool.
            if options.get_username() != plugin_role(plugin) {
                return Err(DbError::Config {
                    reason: "a [db.plugin_pools] URL must log in as the plugin's role (workplace_plugin_<id>)",
                });
            }
            // Lazy: the plugin role may not exist yet (a fresh database, the first upgrade, an
            // `auto_migrate` that runs after the pools are built) or may not be a login role.
            let pool = Db::pool_options(entry.max_connections, cfg.acquire_timeout())
                .connect_lazy_with(cfg.with_startup_parameters(options));
            for schema in schemas {
                pools
                    .by_schema
                    .insert(schema.name().to_owned(), pool.clone());
            }
            pools.plugins.push((plugin.clone(), schemas.clone()));
        }
        Ok(pools)
    }
}

impl Db {
    /// Opens a pool from `cfg`, sized and timed for `kind`, and checks that the server answers.
    ///
    /// # Errors
    /// [`DbError::Config`] for an unusable URL; [`DbError::Unavailable`] when the server cannot
    /// be reached.
    pub async fn connect(cfg: &DbConfig, kind: ProcessKind) -> Result<Db, DbError> {
        Self::connect_inner(cfg.connect_options()?, cfg, kind, None).await
    }

    /// Like [`Db::connect`], but the first query opens the first connection, so a server that
    /// cannot be reached is an error of that query and not of the start. Without plugin pools.
    /// Must be called within a Tokio runtime.
    ///
    /// # Errors
    /// [`DbError::Config`] for an unusable URL.
    pub fn connect_lazily(cfg: &DbConfig, kind: ProcessKind) -> Result<Db, DbError> {
        cfg.check_budget(kind)?;
        let options = cfg.with_startup_parameters(cfg.connect_options()?);
        let pool = |size| {
            Self::pool_options(size, cfg.acquire_timeout()).connect_lazy_with(options.clone())
        };
        let main = pool(cfg.max_connections_for(kind));
        let mut db = Self::from_pool(main, cfg.statement_timeout_for(kind));
        db.listener_pool = pool(cfg.listener_max_connections);
        Ok(db)
    }

    /// Like [`Db::connect`], but with connection options the caller built (tests, tools that get
    /// the server from somewhere other than the URL setting). The startup parameters of `cfg` are
    /// added; its URL is not read.
    ///
    /// # Errors
    /// [`DbError::Unavailable`] when the server cannot be reached.
    pub async fn connect_with(
        options: PgConnectOptions,
        cfg: &DbConfig,
        kind: ProcessKind,
    ) -> Result<Db, DbError> {
        Self::connect_inner(options, cfg, kind, None).await
    }

    /// [`Db::connect_with`] with the migrator order that says which schemas each plugin owns
    /// (tests with fixture plugins; the other connect functions use `migrators.toml`).
    ///
    /// # Errors
    /// As for [`Db::connect_with`], plus [`DbError::Config`] for a `[db.plugin_pools]` entry that
    /// names a plugin `order` does not know.
    pub async fn connect_with_order(
        options: PgConnectOptions,
        cfg: &DbConfig,
        kind: ProcessKind,
        order: &MigrationOrder,
    ) -> Result<Db, DbError> {
        Self::connect_inner(options, cfg, kind, Some(order)).await
    }

    async fn connect_inner(
        options: PgConnectOptions,
        cfg: &DbConfig,
        kind: ProcessKind,
        order: Option<&MigrationOrder>,
    ) -> Result<Db, DbError> {
        cfg.check_budget(kind)?;
        let listener_options = options.clone();
        // The order is read only when there are plugin pools: the default build parses nothing.
        let plugin_pools = if cfg.plugin_pools.is_empty() {
            PluginPools::default()
        } else if let Some(order) = order {
            PluginPools::build(cfg, order)?
        } else {
            let declared = MigrationOrder::declared().map_err(|_| DbError::Config {
                reason: "migrators.toml is invalid",
            })?;
            PluginPools::build(cfg, &declared)?
        };
        let pool = Self::pool_options(cfg.max_connections_for(kind), cfg.acquire_timeout())
            .connect_with(cfg.with_startup_parameters(options))
            .await?;
        let mut db = Self::from_pool(pool, cfg.statement_timeout_for(kind));
        db.plugin_pools = Arc::new(plugin_pools);
        // Lazy: a process that never listens opens no connection.
        db.listener_pool = Self::pool_options(cfg.listener_max_connections, cfg.acquire_timeout())
            .connect_lazy_with(cfg.with_startup_parameters(listener_options));
        Ok(db)
    }

    /// Opens the small pool the projects registry answers lookups from (PJ8i), with
    /// `lookup_max_connections` connections and the lookup acquire timeout. It is separate from
    /// the main pool so that a request holding a main-pool connection never waits on the main
    /// pool for its lookup.
    ///
    /// # Errors
    /// As for [`Db::connect`].
    pub async fn connect_lookup(cfg: &DbConfig, kind: ProcessKind) -> Result<Db, DbError> {
        Self::connect_lookup_with(cfg.connect_options()?, cfg, kind).await
    }

    /// [`Db::connect_lookup`] with connection options the caller built (see
    /// [`Db::connect_with`]).
    ///
    /// # Errors
    /// [`DbError::Unavailable`] when the server cannot be reached.
    pub async fn connect_lookup_with(
        options: PgConnectOptions,
        cfg: &DbConfig,
        kind: ProcessKind,
    ) -> Result<Db, DbError> {
        let pool = Self::pool_options(cfg.lookup_max_connections, cfg.lookup_acquire_timeout())
            .connect_with(cfg.with_startup_parameters(options))
            .await?;
        Ok(Self::from_pool(pool, cfg.statement_timeout_for(kind)))
    }

    /// Pool options with the plan's D15 hook: a connection returned to the pool with a
    /// transaction block still open is closed instead of reused. That covers an aborted
    /// transaction (for example after a failed `BEGIN; SET LOCAL ROLE …` batch) and a healthy
    /// one that sqlx does not know about (a [`Tx::begin`](crate::Tx::begin) cancelled after its
    /// batch was sent: the transaction depth is still 0, so no rollback is queued, and the
    /// switched role would reach the next borrower). The check is
    /// `SELECT statement_timestamp() = transaction_timestamp()` as a simple query: it is true
    /// only when the check itself began its own implicit transaction, so it is false inside an
    /// open block and an error inside an aborted one; either way the connection is closed. The
    /// hook runs in sqlx's background release task, off the request path.
    ///
    /// The check is correct only as a simple query (`raw_sql`). Under the extended protocol the
    /// Parse message starts the implicit transaction before the statement runs, so the two
    /// timestamps differ and the check is false on every clean connection: every release would
    /// close its connection, silently. `a_clean_connection_is_returned_and_reused` guards this.
    ///
    /// Every pool `wrapt-db` builds uses these options; callers that build a pool by hand
    /// should start from them.
    #[must_use]
    pub fn pool_options(max_connections: u32, acquire_timeout: Duration) -> PgPoolOptions {
        PgPoolOptions::new()
            .max_connections(max_connections)
            .acquire_timeout(acquire_timeout)
            .after_release(|conn, _meta| {
                Box::pin(async move {
                    let clean = raw_sql(RELEASE_CHECK_SQL)
                        .fetch_one(conn)
                        .await
                        .ok()
                        .and_then(|row| row.try_get::<bool, _>(0).ok());
                    Ok(clean == Some(true))
                })
            })
    }

    /// Wraps a pool someone else built (see [`Db::pool_options`]).
    #[must_use]
    pub fn from_pool(pool: PgPool, statement_timeout: Duration) -> Db {
        Db {
            listener_pool: pool.clone(),
            pool,
            statement_timeout,
            plugin_pools: Arc::new(PluginPools::default()),
            only_role: None,
        }
    }

    /// This `Db` with the plugin pools of `other`, which both then share: a plugin with a login
    /// of its own uses it through either (ADR-0115).
    #[must_use]
    pub fn with_plugin_pools_of(mut self, other: &Db) -> Db {
        self.plugin_pools = Arc::clone(&other.plugin_pools);
        self
    }

    /// The pool that serves a transaction of `schema`: the plugin's own pool when its plugin has
    /// an entry in `[db.plugin_pools]`, else the main pool. Modules keep passing the shared `Db`;
    /// [`Tx::begin`](crate::Tx::begin) routes by schema through this.
    #[must_use]
    pub fn for_schema(&self, schema: &Schema) -> &PgPool {
        self.plugin_pools
            .by_schema
            .get(schema.name())
            .unwrap_or(&self.pool)
    }

    /// Whether transactions of `schema` run on a plugin pool of their own.
    #[must_use]
    pub fn uses_plugin_pool(&self, schema: &Schema) -> bool {
        self.plugin_pools.by_schema.contains_key(schema.name())
    }

    /// How many plugin pools this `Db` has (0 unless `[db.plugin_pools]` has entries).
    #[must_use]
    pub fn plugin_pool_count(&self) -> usize {
        self.plugin_pools.plugins.len()
    }

    pub(crate) fn plugin_pools(&self) -> &PluginPools {
        &self.plugin_pools
    }

    /// The underlying pool.
    #[must_use]
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// The pool `PgListener`s connect from (`[db] listener_max_connections`, counted in the
    /// connection budget). A listener holds its connection while it listens, so every `LISTEN`
    /// uses this pool and never the request pool. A `Db` from [`Db::from_pool`] returns its only
    /// pool.
    #[must_use]
    pub fn listener_pool(&self) -> &PgPool {
        &self.listener_pool
    }

    /// The default statement timeout of a transaction begun on this `Db`.
    #[must_use]
    pub fn statement_timeout(&self) -> Duration {
        self.statement_timeout
    }

    /// A copy that shares the pool but has another default statement timeout (a job kind's
    /// override).
    #[must_use]
    pub fn with_statement_timeout(&self, statement_timeout: Duration) -> Db {
        Db {
            pool: self.pool.clone(),
            listener_pool: self.listener_pool.clone(),
            statement_timeout,
            plugin_pools: Arc::clone(&self.plugin_pools),
            only_role: self.only_role.clone(),
        }
    }

    /// A copy whose transactions all run as the role of `schema`, also those that name another
    /// schema. For the program of a plugin: its login has one role, and it reaches the tables of
    /// the platform through database functions that look at the login.
    #[must_use]
    pub fn only_as(&self, schema: Schema) -> Db {
        Db {
            only_role: Some(schema),
            ..self.clone()
        }
    }

    /// Whether this is such a copy, which reads no table of the platform itself.
    #[must_use]
    pub const fn has_one_role(&self) -> bool {
        self.only_role.is_some()
    }

    pub(crate) fn role_for<'a>(&'a self, schema: &'a Schema) -> &'a Schema {
        self.only_role.as_ref().unwrap_or(schema)
    }
}
