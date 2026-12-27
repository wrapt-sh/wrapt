//! Test support (feature `testing`): isolated, prefixed databases on the ClickHouse server named
//! by `WRAPT_TEST_CLICKHOUSE_URL`, `WRAPT_TEST_CLICKHOUSE_USER` and
//! `WRAPT_TEST_CLICKHOUSE_PASSWORD`.
//!
//! When the variables are unset the tests skip with a message, unless the `CI` environment
//! variable is set, where they panic (a CI job without ClickHouse must not pass green). Every
//! test gets a random `t<12 hex>_` prefix, so parallel tests and lanes never share objects; the
//! prefixed databases are dropped when [`TestClickHouse`] is dropped, unless
//! `WRAPT_TEST_KEEP_DB=1`.

#![allow(clippy::print_stderr, clippy::expect_used, clippy::unwrap_used)]

use std::sync::{Arc, Mutex};

use wrapt_config::Secret;

use crate::migrate::{Databases, LockError, MigrationGuard, MigrationLock};
use crate::{ClickHouse, ClickHouseConfig};

/// The user ClickHouse dictionary sources connect as (plan D5): passwordless, local only.
pub const DICT_USER: &str = "harness_dict";

/// An in-process [`MigrationLock`]: clones share one lock.
#[derive(Debug, Clone, Default)]
pub struct InProcessLock(Arc<tokio::sync::Mutex<()>>);

#[async_trait::async_trait]
impl MigrationLock for InProcessLock {
    async fn acquire(&self) -> Result<MigrationGuard, LockError> {
        Ok(MigrationGuard::new(Arc::clone(&self.0).lock_owned().await))
    }
}

/// A connection to the test server and the databases one test created.
pub struct TestClickHouse {
    config: ClickHouseConfig,
    prefix: String,
    created: Mutex<Vec<String>>,
    lock: InProcessLock,
}

impl std::fmt::Debug for TestClickHouse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TestClickHouse")
            .field("url", &self.config.url)
            .field("prefix", &self.prefix)
            .finish_non_exhaustive()
    }
}

impl TestClickHouse {
    /// Connects to the test server, or returns `None` after printing why `test_name` is skipped.
    /// Panics when the variables are unset and `CI` is set.
    #[must_use]
    pub fn require(test_name: &str) -> Option<Self> {
        let get = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        let (Some(url), Some(password)) = (
            get("WRAPT_TEST_CLICKHOUSE_URL"),
            get("WRAPT_TEST_CLICKHOUSE_PASSWORD"),
        ) else {
            assert!(
                std::env::var_os("CI").is_none(),
                "WRAPT_TEST_CLICKHOUSE_* is not set but CI is: the ClickHouse tests must run in CI"
            );
            eprintln!("skipping {test_name}: WRAPT_TEST_CLICKHOUSE_URL/_PASSWORD are not set");
            return None;
        };
        let mut config = ClickHouseConfig::new(url, Secret::new(password));
        if let Some(user) = get("WRAPT_TEST_CLICKHOUSE_USER") {
            config.user = user;
        }
        // The tail of a UUIDv7 is random; its head is the clock.
        let random = uuid::Uuid::now_v7().simple().to_string();
        let prefix = format!("t{}_", &random[random.len() - 12..]);
        Some(Self {
            config,
            prefix,
            created: Mutex::new(Vec::new()),
            lock: InProcessLock::default(),
        })
    }

    /// The random database prefix (`t<12 hex>_`).
    #[must_use]
    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    /// The configuration of the test server.
    #[must_use]
    pub fn config(&self) -> &ClickHouseConfig {
        &self.config
    }

    /// A [`Databases`] map that maps each placeholder to `<prefix><placeholder>`. The databases
    /// are dropped with this value.
    #[must_use]
    pub fn databases(&self, names: &[&str]) -> Databases {
        let dbs = Databases::with_prefix(&self.prefix, names);
        let mut created = self.created.lock().unwrap();
        created.extend(dbs.iter().map(|(_, actual)| actual.to_owned()));
        dbs
    }

    /// A handle to the test server that carries `dbs`.
    #[must_use]
    pub fn handle(&self, dbs: Databases) -> ClickHouse {
        ClickHouse::connect(&self.config)
            .expect("the test configuration is valid")
            .with_databases(dbs)
    }

    /// A lock shared by every use of this value (clones share it).
    #[must_use]
    pub fn lock(&self) -> InProcessLock {
        self.lock.clone()
    }

    /// Creates the shared dictionary-source user (`CREATE USER IF NOT EXISTS`, one per server).
    /// A concurrent "already exists" race from another test is retried once.
    ///
    /// # Panics
    /// When the user cannot be created.
    pub async fn ensure_dict_user(&self) {
        let ch = self.handle(Databases::default());
        let sql =
            format!("CREATE USER IF NOT EXISTS {DICT_USER} IDENTIFIED WITH no_password HOST LOCAL");
        if ch.execute(&sql).await.is_err() {
            ch.execute(&sql)
                .await
                .expect("create the dictionary source user");
        }
    }
}

impl Drop for TestClickHouse {
    fn drop(&mut self) {
        let mut names = std::mem::take(&mut *self.created.lock().unwrap());
        if names.is_empty() {
            return;
        }
        if std::env::var("WRAPT_TEST_KEEP_DB").is_ok_and(|v| v == "1") {
            eprintln!(
                "WRAPT_TEST_KEEP_DB=1: kept ClickHouse databases {} on {}",
                names.join(", "),
                self.config.url
            );
            return;
        }
        let prefix = self.prefix.clone();
        let config = ClickHouseConfig {
            url: self.config.url.clone(),
            user: self.config.user.clone(),
            password: Secret::new(self.config.password.expose()),
            request_timeout_secs: self.config.request_timeout_secs,
        };
        // A helper thread with its own runtime: Drop may run inside a Tokio runtime.
        let _ = std::thread::spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            runtime.block_on(async {
                let Ok(ch) = ClickHouse::connect(&config) else {
                    return;
                };
                // Databases the code under test created under this prefix (for example Revenue's
                // `<prefix>revenue_b<n>` build databases) were never registered above.
                let sql =
                    format!("SELECT name FROM system.databases WHERE startsWith(name, '{prefix}')");
                if let Ok(found) = ch.client().query_raw(&sql).fetch_all::<String>().await {
                    for name in found {
                        if !names.contains(&name) {
                            names.push(name);
                        }
                    }
                }
                for name in names {
                    if let Err(e) = ch
                        .execute(&format!("DROP DATABASE IF EXISTS {name} SYNC"))
                        .await
                    {
                        eprintln!("could not drop test database {name}: {e}");
                    }
                }
            });
        })
        .join();
    }
}
