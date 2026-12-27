//! [`DbConfig`]: the `[db]` section of the configuration (plan D12).

use std::collections::BTreeMap;
use std::str::FromStr;
use std::time::Duration;

use garde::Validate;
use serde::{Deserialize, Serialize};
use sqlx::postgres::PgConnectOptions;
use wrapt_config::Secret;

use crate::DbError;

/// Which kind of process opens the pool; it sets the defaults that `[db]` leaves out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessKind {
    /// The HTTP server: 30 connections, statement timeout 5 s.
    Server,
    /// A worker: 20 connections, statement timeout 60 s.
    Worker,
}

impl ProcessKind {
    /// The default pool size.
    #[must_use]
    pub const fn default_max_connections(self) -> u32 {
        match self {
            Self::Server => 30,
            Self::Worker => 20,
        }
    }

    /// The default statement timeout.
    #[must_use]
    pub const fn default_statement_timeout(self) -> Duration {
        match self {
            Self::Server => Duration::from_secs(5),
            Self::Worker => Duration::from_secs(60),
        }
    }
}

/// The size of the DDL pool the app builds for runtime DDL (partition management, erasure): it
/// counts in `[db] connections_budget`.
pub const DDL_POOL_MAX_CONNECTIONS: u32 = 2;

/// The default size of the listener pool (`[db] listener_max_connections`): the five long-lived
/// `LISTEN` connections (settings, realtime, events, Collab, Notes Collab) plus the three
/// permits of the threads command waits (ADR-0003).
pub const DEFAULT_LISTENER_MAX_CONNECTIONS: u32 = 8;

/// One `[db.plugin_pools.<plugin id>]` entry: the pool a plugin's transactions use instead of the
/// main pool (ADR-0115, PL1b-2).
///
/// ```toml
/// [db.plugin_pools.tasks]
/// url = "postgres://workplace_plugin_tasks:...@db.example:5432/harness"
/// max_connections = 5
/// ```
///
/// The URL logs in as the plugin's login role (`workplace_plugin_<id>`, enabled by the operator
/// with `ALTER ROLE ... LOGIN PASSWORD`); the pool is built lazily.
///
/// Some plugins have a floor on `max_connections`: `mail` needs at least 2, because a send keeps
/// the purge fence's transaction on one connection for the whole Gmail call and commits its claim
/// on another (ADR-0110 section 11). A smaller entry is refused at start-up with
/// [`DbError::Config`](crate::DbError::Config); without an entry Mail uses the main pool.
#[derive(Debug, Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct PluginPoolConfig {
    /// The connection URL, with the plugin role's credentials.
    #[garde(skip)]
    pub url: Secret,
    /// The largest size of this plugin's pool.
    #[garde(range(min = 1, max = 1_000))]
    pub max_connections: u32,
}

const fn default_acquire_timeout_ms() -> u64 {
    3_000
}

const fn default_lookup_max_connections() -> u32 {
    4
}

const fn default_lookup_acquire_timeout_ms() -> u64 {
    2_000
}

const fn default_listener_max_connections() -> u32 {
    DEFAULT_LISTENER_MAX_CONNECTIONS
}

const fn default_idle_in_transaction_timeout_ms() -> u64 {
    30_000
}

/// The `[db]` section. Nest it in a root config struct with `#[garde(dive)]` and load it with
/// `wrapt_config::Loader`.
///
/// ```toml
/// [db]
/// url = "postgres://harness_app@db.example:5432/harness"
/// max_connections = 30          # optional; 30 for the server, 20 for a worker
/// acquire_timeout_ms = 3000
/// statement_timeout_ms = 5000   # optional; 5000 for the server, 60000 for a worker
/// idle_in_transaction_timeout_ms = 30000
/// lookup_max_connections = 4    # the registry's own pool (PJ8i)
/// lookup_acquire_timeout_ms = 2000
/// listener_max_connections = 8  # the LISTEN pool, counted in the budget
/// connections_budget = 80       # optional; the pools together may not exceed it
///
/// [db.plugin_pools.tasks]       # optional; a plugin's own pool, see PluginPoolConfig
/// url = "postgres://workplace_plugin_tasks@db.example:5432/harness"
/// max_connections = 5
/// ```
///
/// `Debug` and serialization never show the URL's password (it is a [`Secret`]).
#[derive(Debug, Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct DbConfig {
    /// The connection URL, with credentials.
    #[garde(skip)]
    pub url: Secret,
    /// The largest pool size; `None` takes the [`ProcessKind`] default.
    #[serde(default)]
    #[garde(range(min = 1, max = 1_000))]
    pub max_connections: Option<u32>,
    /// How long a caller waits for a free connection, in milliseconds.
    #[serde(default = "default_acquire_timeout_ms")]
    #[garde(range(min = 1, max = 60_000))]
    pub acquire_timeout_ms: u64,
    /// The default statement timeout of a transaction, in milliseconds; `None` takes the
    /// [`ProcessKind`] default.
    #[serde(default)]
    #[garde(range(min = 1, max = 3_600_000))]
    pub statement_timeout_ms: Option<u64>,
    /// How long a transaction may sit idle before the server ends the session, in milliseconds.
    /// Sent as a connection startup parameter so it holds whatever the server default is.
    #[serde(default = "default_idle_in_transaction_timeout_ms")]
    #[garde(range(min = 1, max = 3_600_000))]
    pub idle_in_transaction_timeout_ms: u64,
    /// The size of the pool the projects registry answers lookups from (PJ8i). It is separate
    /// from the main pool so a request that holds a main-pool connection never waits on the main
    /// pool for its lookup.
    #[serde(default = "default_lookup_max_connections")]
    #[garde(range(min = 1, max = 100))]
    pub lookup_max_connections: u32,
    /// How long a lookup waits for a connection of its own pool, in milliseconds.
    #[serde(default = "default_lookup_acquire_timeout_ms")]
    #[garde(range(min = 1, max = 60_000))]
    pub lookup_acquire_timeout_ms: u64,
    /// The size of the pool `LISTEN` connections come from (`Db::listener_pool`). A listener holds
    /// its connection for as long as it listens, so it never comes out of the request pool. At least 5: the five long-lived listeners each hold one for the life of the process.
    #[serde(default = "default_listener_max_connections")]
    #[garde(range(min = 5, max = 100))]
    pub listener_max_connections: u32,
    /// Pools of their own for some plugins, by plugin id (`[db.plugin_pools.<id>]`). Empty by
    /// default: every plugin then uses the main pool, exactly as before.
    #[serde(default)]
    #[garde(dive)]
    pub plugin_pools: BTreeMap<String, PluginPoolConfig>,
    /// The most connections the process may hold in all its pools: the main, lookup, listener and DDL
    /// pools plus the plugin pools. When set, a configuration that adds up to more fails at start-up.
    /// Nothing is measured; the sizes are summed. `None` checks nothing.
    #[serde(default)]
    #[garde(inner(range(min = 1, max = 100_000)))]
    pub connections_budget: Option<u32>,
}

impl DbConfig {
    /// A configuration for `url` with every other setting at its default.
    #[must_use]
    pub fn new(url: Secret) -> Self {
        Self {
            url,
            max_connections: None,
            acquire_timeout_ms: default_acquire_timeout_ms(),
            statement_timeout_ms: None,
            idle_in_transaction_timeout_ms: default_idle_in_transaction_timeout_ms(),
            lookup_max_connections: default_lookup_max_connections(),
            lookup_acquire_timeout_ms: default_lookup_acquire_timeout_ms(),
            listener_max_connections: default_listener_max_connections(),
            plugin_pools: BTreeMap::new(),
            connections_budget: None,
        }
    }

    /// Checks the pool sizes against `connections_budget`: the main pool for `kind`, the lookup
    /// pool, the listener pool, the DDL pool ([`DDL_POOL_MAX_CONNECTIONS`]) and every plugin pool must add up to at
    /// most the budget. Nothing is checked when no budget is set.
    ///
    /// # Errors
    /// [`DbError::ConnectionBudget`] when the sum is over the budget.
    pub fn check_budget(&self, kind: ProcessKind) -> Result<(), DbError> {
        let Some(budget) = self.connections_budget else {
            return Ok(());
        };
        let plugins: u32 = self.plugin_pools.values().map(|p| p.max_connections).sum();
        let configured = self
            .max_connections_for(kind)
            .saturating_add(self.lookup_max_connections)
            .saturating_add(self.listener_max_connections)
            .saturating_add(DDL_POOL_MAX_CONNECTIONS)
            .saturating_add(plugins);
        if configured > budget {
            return Err(DbError::ConnectionBudget { configured, budget });
        }
        Ok(())
    }

    /// The acquire timeout of the registry's lookup pool.
    #[must_use]
    pub fn lookup_acquire_timeout(&self) -> Duration {
        Duration::from_millis(self.lookup_acquire_timeout_ms)
    }

    /// The pool size for `kind`.
    #[must_use]
    pub fn max_connections_for(&self, kind: ProcessKind) -> u32 {
        self.max_connections
            .unwrap_or_else(|| kind.default_max_connections())
    }

    /// The default statement timeout for `kind`.
    #[must_use]
    pub fn statement_timeout_for(&self, kind: ProcessKind) -> Duration {
        self.statement_timeout_ms
            .map_or_else(|| kind.default_statement_timeout(), Duration::from_millis)
    }

    /// The acquire timeout.
    #[must_use]
    pub fn acquire_timeout(&self) -> Duration {
        Duration::from_millis(self.acquire_timeout_ms)
    }

    /// Connection options from the URL, plus the idle-in-transaction timeout as a startup
    /// parameter.
    ///
    /// # Errors
    /// [`DbError::Config`] when the URL cannot be parsed. The URL is not shown.
    pub fn connect_options(&self) -> Result<PgConnectOptions, DbError> {
        let options =
            PgConnectOptions::from_str(self.url.expose()).map_err(|_| DbError::Config {
                reason: "the URL cannot be parsed",
            })?;
        Ok(self.with_startup_parameters(options))
    }

    /// `options` plus this configuration's startup parameters (the idle-in-transaction timeout).
    #[must_use]
    pub fn with_startup_parameters(&self, options: PgConnectOptions) -> PgConnectOptions {
        options.options([(
            "idle_in_transaction_session_timeout",
            self.idle_in_transaction_timeout_ms,
        )])
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use wrapt_config::{ConfigError, Loader};

    use super::*;

    #[derive(Debug, Deserialize, Validate)]
    struct Root {
        #[garde(dive)]
        db: DbConfig,
    }

    fn load(toml: &str, env: &[(&str, &str)]) -> Result<Root, ConfigError> {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("default.toml"), toml).unwrap();
        Loader::new()
            .dir(dir.path())
            .environment(env.iter().copied())
            .load()
    }

    const MINIMAL: &str = "[db]\nurl = \"postgres://wrapt_app:pw-123@db.example/wrapt\"\n";

    #[test]
    fn defaults_per_process_kind() {
        let root = load(MINIMAL, &[]).unwrap();
        let cfg = &root.db;
        assert_eq!(cfg.max_connections_for(ProcessKind::Server), 30);
        assert_eq!(cfg.max_connections_for(ProcessKind::Worker), 20);
        assert_eq!(
            cfg.statement_timeout_for(ProcessKind::Server),
            Duration::from_secs(5)
        );
        assert_eq!(
            cfg.statement_timeout_for(ProcessKind::Worker),
            Duration::from_secs(60)
        );
        assert_eq!(cfg.acquire_timeout(), Duration::from_secs(3));
        assert_eq!(cfg.idle_in_transaction_timeout_ms, 30_000);
        assert_eq!(cfg.lookup_max_connections, 4);
        assert_eq!(cfg.listener_max_connections, 8);
        assert_eq!(cfg.lookup_acquire_timeout(), Duration::from_secs(2));
    }

    #[test]
    fn the_lookup_pool_is_configurable_and_range_checked() {
        let root = load(
            "[db]\nurl = \"postgres://h@db.example/x\"\nlookup_max_connections = 7\nlookup_acquire_timeout_ms = 900\n",
            &[],
        )
        .unwrap();
        assert_eq!(root.db.lookup_max_connections, 7);
        assert_eq!(root.db.lookup_acquire_timeout(), Duration::from_millis(900));
        assert!(
            load(
                "[db]\nurl = \"postgres://h@db.example/x\"\nlookup_max_connections = 0\n",
                &[]
            )
            .is_err()
        );
    }

    #[test]
    fn the_listener_pool_must_hold_the_five_long_lived_listeners() {
        let load_with = |n: u32| {
            load(
                &format!(
                    "[db]\nurl = \"postgres://h@db.example/x\"\nlistener_max_connections = {n}\n"
                ),
                &[],
            )
        };
        assert!(load_with(4).is_err());
        assert!(load_with(1).is_err());
        assert_eq!(load_with(5).unwrap().db.listener_max_connections, 5);
    }

    #[test]
    fn explicit_values_win_over_the_kind_defaults() {
        let root = load(
            "[db]\nurl = \"postgres://h@db.example/x\"\nmax_connections = 12\nstatement_timeout_ms = 250\nacquire_timeout_ms = 500\nidle_in_transaction_timeout_ms = 1000\n",
            &[],
        )
        .unwrap();
        let cfg = &root.db;
        assert_eq!(cfg.max_connections_for(ProcessKind::Worker), 12);
        assert_eq!(
            cfg.statement_timeout_for(ProcessKind::Worker),
            Duration::from_millis(250)
        );
        assert_eq!(cfg.acquire_timeout(), Duration::from_millis(500));
        assert_eq!(cfg.idle_in_transaction_timeout_ms, 1000);
    }

    #[test]
    fn an_environment_variable_overrides_the_file() {
        let root = load(MINIMAL, &[("WRAPT__DB__MAX_CONNECTIONS", "7")]).unwrap();
        assert_eq!(root.db.max_connections, Some(7));
    }

    #[test]
    fn unknown_keys_are_rejected() {
        let err = load(&format!("{MINIMAL}max_conections = 3\n"), &[]).unwrap_err();
        assert!(matches!(err, ConfigError::Parse(_)), "{err}");
    }

    #[test]
    fn out_of_range_values_fail_validation() {
        for bad in [
            "max_connections = 0",
            "max_connections = 5000",
            "acquire_timeout_ms = 0",
            "acquire_timeout_ms = 600000",
            "statement_timeout_ms = 0",
            "idle_in_transaction_timeout_ms = 0",
        ] {
            let err = load(&format!("{MINIMAL}{bad}\n"), &[]).unwrap_err();
            assert!(
                matches!(err, ConfigError::Validation { .. }),
                "{bad}: {err}"
            );
        }
    }

    #[test]
    fn the_url_is_required() {
        assert!(load("[db]\nmax_connections = 3\n", &[]).is_err());
    }

    #[test]
    fn debug_and_serialization_hide_the_password() {
        let root = load(MINIMAL, &[]).unwrap();
        assert!(!format!("{:?}", root.db).contains("pw-123"));
        assert!(
            !wrapt_config::effective_config(&root.db)
                .to_string()
                .contains("pw-123")
        );
    }

    #[test]
    fn the_idle_timeout_becomes_a_startup_parameter() {
        let root = load(MINIMAL, &[]).unwrap();
        let options = root.db.connect_options().unwrap();
        assert_eq!(options.get_host(), "db.example");
        assert_eq!(
            options.get_options(),
            Some("-c idle_in_transaction_session_timeout=30000")
        );
    }

    #[test]
    fn a_bad_url_is_a_config_error_without_the_value() {
        let cfg = DbConfig::new(Secret::new("not a url pw-123"));
        let err = cfg.connect_options().unwrap_err();
        assert!(matches!(err, DbError::Config { .. }));
        assert!(!format!("{err} {err:?}").contains("pw-123"));
    }
}
