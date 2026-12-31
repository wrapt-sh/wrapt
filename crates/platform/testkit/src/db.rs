//! [`TestDb`]: a database of its own for one test (plan D8).

use std::fmt;
use std::thread;
use std::time::Duration;

use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, PgConnection, PgPool, raw_sql};
use uuid::Uuid;
use wrapt_db::Db;
use wrapt_db::migrate::MigrationPlan;

use crate::TestKitError;
use crate::plan::{core_plan, workspace_plan};
use crate::template;
use crate::url::{ServerUrl, TestEnv};

/// Connections the `harness_app` pool may hold.
const APP_POOL_SIZE: u32 = 4;
/// Connections the admin pool may hold.
const ADMIN_POOL_SIZE: u32 = 2;
/// How long a test waits for a free connection.
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(10);
/// The statement timeout of [`TestDb::db`] (the server default, ADR-0003).
const STATEMENT_TIMEOUT: Duration = Duration::from_secs(5);

/// How long [`TestDb::close`] waits for each pool to close before it drops the database anyway.
const POOL_CLOSE_WAIT: Duration = Duration::from_secs(2);

/// A database created for one test.
///
/// A test may end with [`TestDb::close`], which closes both pools on the test's own runtime and
/// then removes the database (`DROP DATABASE … WITH (FORCE)`). Dropping a `TestDb` is also enough
/// and never waits for the pools: it marks both pools closed (nothing new is handed out) and
/// force-drops the database from a helper thread with its own runtime, which terminates any
/// connection still open. A `close` that fails or is cancelled leaves the cleanup to `Drop`.
///
/// Neither removes the database when the thread is panicking or keep-mode
/// (`WRAPT_TEST_KEEP_DB=1`) is on: then it is kept and its name and a password-free URL go to
/// stderr, and `Drop` hands the close of both pools to the test's runtime, if there is one.
///
/// [`TestDb::new`] and [`TestDb::with_plan`] clone a migrated template (built once per plan and
/// server, see [`TestDb::template_name`]); [`TestDb::empty`] gives an unmigrated database.
pub struct TestDb {
    name: String,
    server: ServerUrl,
    keep: bool,
    admin: PgPool,
    db: Db,
    template: Option<String>,
    built_template: bool,
    /// Set once [`TestDb::close`] has dropped the database (or announced it in keep-mode); `Drop`
    /// then has nothing left to do.
    finished: bool,
}

impl fmt::Debug for TestDb {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TestDb")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl TestDb {
    /// A clone of the template of [`workspace_plan`]: every migrator of `migrators.toml`, applied.
    /// With `WRAPT_TEST_CORE_ONLY=1` it is the template of [`core_plan`](crate::core_plan), without
    /// the schemas of our plugins.
    ///
    /// # Errors
    /// [`TestKitError`] when no server is configured, the plan cannot be loaded, the template
    /// cannot be built or the clone fails.
    pub async fn new() -> Result<TestDb, TestKitError> {
        Self::new_in(&TestEnv::from_process()).await
    }

    /// [`TestDb::new`] with settings from `env` instead of the process environment.
    ///
    /// # Errors
    /// As for [`TestDb::new`].
    pub async fn new_in(env: &TestEnv) -> Result<TestDb, TestKitError> {
        let plan = if env.core_only() {
            core_plan().await?
        } else {
            workspace_plan().await?
        };
        Self::with_plan_in(env, &plan).await
    }

    /// A clone of the template for `plan`. The template `wrapt_tpl_<hash>` is built on first
    /// use (under an advisory lock, so concurrent test processes build it once) and reused.
    ///
    /// # Errors
    /// As for [`TestDb::new`].
    pub async fn with_plan(plan: &MigrationPlan) -> Result<TestDb, TestKitError> {
        Self::with_plan_in(&TestEnv::from_process(), plan).await
    }

    /// [`TestDb::with_plan`] with settings from `env`.
    ///
    /// # Errors
    /// As for [`TestDb::new`].
    pub async fn with_plan_in(env: &TestEnv, plan: &MigrationPlan) -> Result<TestDb, TestKitError> {
        let server = ServerUrl::resolve(env)?;
        let (template, built) = template::ensure(&server, plan).await?;
        let name = new_name();
        template::clone_database(&server, &template, &name).await?;
        Ok(Self::assemble(name, server, env, Some(template), built))
    }

    /// Removes the template database of `plan`, for tests that built one of their own (a plan
    /// unique to the run). Sets `IS_TEMPLATE false` first, since PostgreSQL refuses to drop a
    /// template. Does nothing when the template does not exist.
    ///
    /// # Errors
    /// [`TestKitError`] when no server is configured or the drop fails.
    pub async fn drop_template(plan: &MigrationPlan) -> Result<(), TestKitError> {
        let server = ServerUrl::resolve(&TestEnv::from_process())?;
        template::drop_template(&server, plan).await
    }

    /// The name of the template database for `plan`: `wrapt_tpl_<16 hex>`.
    #[must_use]
    pub fn template_name_for(plan: &MigrationPlan) -> String {
        template::template_name(plan)
    }

    /// A new empty database (no migrations, no roles of the Wrapt model) named
    /// `t_<uuidv7, simple form>`.
    ///
    /// # Errors
    /// [`TestKitError`] when no server is configured or it cannot create the database.
    pub async fn empty() -> Result<TestDb, TestKitError> {
        Self::empty_in(&TestEnv::from_process()).await
    }

    /// [`TestDb::empty`] with settings from `env` instead of the process environment.
    ///
    /// # Errors
    /// As for [`TestDb::empty`].
    pub async fn empty_in(env: &TestEnv) -> Result<TestDb, TestKitError> {
        let server = ServerUrl::resolve(env)?;
        let name = new_name();
        let mut maintenance = PgConnection::connect_with(&server.options())
            .await
            .map_err(TestKitError::database(
                "connecting to the maintenance database",
            ))?;
        let created = template::exec(
            &mut maintenance,
            format!("CREATE DATABASE \"{name}\""),
            &format!("creating database {name}"),
        )
        .await;
        // Closing is best effort; the connection is done either way.
        let _ = maintenance.close().await;
        created?;
        Ok(Self::assemble(name, server, env, None, false))
    }

    fn assemble(
        name: String,
        server: ServerUrl,
        env: &TestEnv,
        template: Option<String>,
        built_template: bool,
    ) -> TestDb {
        let admin = Db::pool_options(ADMIN_POOL_SIZE, ACQUIRE_TIMEOUT)
            .connect_lazy_with(server.options_for(&name));
        // The application pool: connections run as `harness_app`, so tests see the production
        // role model (no privileges outside a `Tx`). Lazy, so it works on an empty database
        // until `run_all` has created the role and the first connection is made.
        let app = Db::pool_options(APP_POOL_SIZE, ACQUIRE_TIMEOUT)
            .after_connect(|conn, _meta| {
                Box::pin(async move {
                    raw_sql("SET SESSION AUTHORIZATION harness_app")
                        .execute(conn)
                        .await?;
                    Ok(())
                })
            })
            .connect_lazy_with(server.options_for(&name));
        TestDb {
            name,
            keep: env.keep_db(),
            server,
            admin,
            db: Db::from_pool(app, STATEMENT_TIMEOUT),
            template,
            built_template,
            finished: false,
        }
    }

    /// Ends the test's use of the database: closes both pools (each waits at most two seconds for
    /// a connection a test still holds through a cloned pool), then drops the database with
    /// `DROP DATABASE … WITH (FORCE)` on a new maintenance connection. In keep-mode, or while the
    /// thread is panicking, the pools are still closed but the database is kept and announced as
    /// `Drop` does.
    ///
    /// If this returns an error, or its future is dropped before it finishes, the database is not
    /// marked finished and `Drop` removes it.
    ///
    /// # Errors
    /// [`TestKitError::Database`] when the maintenance connection or the drop fails.
    pub async fn close(mut self) -> Result<(), TestKitError> {
        for pool in [&self.admin, self.db.pool()] {
            // Bounded: a held connection would make `close` wait for it, and the forced drop
            // below deals with it anyway. Also in keep-mode, so a kept database does not keep
            // the test's sessions open.
            let _ = tokio::time::timeout(POOL_CLOSE_WAIT, pool.close()).await;
        }
        if self.announce_if_kept() {
            self.finished = true;
            return Ok(());
        }
        force_drop_database(&self.server.options(), &self.name)
            .await
            .map_err(TestKitError::database("dropping the test database"))?;
        self.finished = true;
        Ok(())
    }

    /// Announces the database on stderr when it is to be kept; whether it is.
    #[allow(clippy::print_stderr)] // a kept database must be announced; test output is the channel
    fn announce_if_kept(&self) -> bool {
        let reason = if thread::panicking() {
            "the test panicked"
        } else if self.keep {
            "WRAPT_TEST_KEEP_DB=1"
        } else {
            return false;
        };
        eprintln!(
            "wrapt-testkit: keeping database {} ({reason}); connect with {}",
            self.name,
            self.url_without_password()
        );
        true
    }

    /// The database name, `t_<uuidv7>`.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The template this database was cloned from, `None` for [`TestDb::empty`].
    #[must_use]
    pub fn template_name(&self) -> Option<&str> {
        self.template.as_deref()
    }

    /// Whether the call that made this database also built its template (as opposed to finding
    /// it ready).
    #[must_use]
    pub fn built_template(&self) -> bool {
        self.built_template
    }

    /// A superuser pool (2 connections) on this database, for setup and inspection.
    #[must_use]
    pub fn admin(&self) -> &PgPool {
        &self.admin
    }

    /// The application [`Db`]: 4 lazy connections, statement timeout 5 s, and every connection
    /// runs `SET SESSION AUTHORIZATION harness_app` after connecting, so it has the production
    /// role model (no privileges outside a [`Tx`](wrapt_db::Tx)). On [`TestDb::empty`] it works
    /// once `wrapt_db::migrate::run_all` has created the roles.
    #[must_use]
    pub fn db(&self) -> &Db {
        &self.db
    }

    /// Connection options (superuser) for this database, for building a pool or connection of
    /// your own.
    #[must_use]
    pub fn connect_options(&self) -> PgConnectOptions {
        self.server.options_for(&self.name)
    }

    /// A URL for this database that includes the password, for handing to a child process in an
    /// environment variable. Never print it.
    #[must_use]
    pub fn url_with_password(&self) -> String {
        self.server.secret_url(&self.name)
    }

    /// Like [`TestDb::url_with_password`], for another database on the same server (one the test
    /// creates itself). Never print it.
    #[must_use]
    pub fn url_with_password_for(&self, database: &str) -> String {
        self.server.secret_url(database)
    }

    /// A new dedicated superuser connection to this database (for `run_all`, which needs its own).
    ///
    /// # Errors
    /// [`TestKitError::Database`] when the connection fails.
    pub async fn connect_admin(&self) -> Result<PgConnection, TestKitError> {
        PgConnection::connect_with(&self.server.options_for(&self.name))
            .await
            .map_err(TestKitError::database("connecting to the test database"))
    }

    /// A URL for this database without the password.
    #[must_use]
    pub fn url_without_password(&self) -> String {
        self.server.display_url(&self.name)
    }

    /// A new dedicated connection to the server's maintenance database (superuser), for
    /// cluster-wide work such as dropping roles.
    ///
    /// # Errors
    /// [`TestKitError::Database`] when the connection fails.
    pub async fn connect_server(&self) -> Result<PgConnection, TestKitError> {
        PgConnection::connect_with(&self.server.options())
            .await
            .map_err(TestKitError::database(
                "connecting to the maintenance database",
            ))
    }
}

/// How often [`force_drop_database`] looks whether the sessions it ended are gone.
const SESSION_CHECKS: u32 = 200;

fn new_name() -> String {
    format!("t_{}", Uuid::now_v7().simple())
}

/// `DROP DATABASE … WITH (FORCE)` on a new connection to the maintenance database.
///
/// Postgres ends the open sessions itself, but then looks again only after 100 ms, which is a
/// large part of a short test. So the sessions are ended first and awaited in short steps; the
/// forced drop still ends one that arrives in between.
async fn force_drop_database(options: &PgConnectOptions, name: &str) -> Result<(), sqlx::Error> {
    let mut conn = PgConnection::connect_with(options).await?;
    for _ in 0..SESSION_CHECKS {
        let left: i64 = sqlx::query_scalar(
            "SELECT count(pg_terminate_backend(pid)) FROM pg_stat_activity WHERE datname = $1",
        )
        .bind(name)
        .fetch_one(&mut conn)
        .await?;
        if left == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let dropped = raw_sql(sqlx::AssertSqlSafe(format!(
        "DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"
    )))
    .execute(&mut conn)
    .await;
    let _ = conn.close().await;
    dropped.map(|_| ())
}

impl Drop for TestDb {
    fn drop(&mut self) {
        // Marks both pools closed at once (sqlx does that synchronously): nothing new is handed
        // out, and a connection that comes back is closed. The awaited body of `Pool::close` is
        // what closes connections already idle, and a destructor cannot await it.
        drop(self.admin.close());
        drop(self.db.pool().close());
        if self.finished {
            return;
        }
        if self.announce_if_kept() {
            // Kept database: drive the close on the test's runtime. It runs when the runtime gets
            // a turn and, once every checked-out connection has come back, closes the idle
            // connections of pool clones the test still holds (or they end with the runtime).
            // Without a runtime there is nothing more to do.
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                for pool in [self.admin.clone(), self.db.pool().clone()] {
                    drop(handle.spawn(async move { pool.close().await }));
                }
            }
            return;
        }
        // Otherwise the forced drop below terminates whatever is still open; waiting for the
        // connections to come back would need this runtime's turn.
        let name = self.name.clone();
        let options = self.server.options();
        // Dropping needs async I/O but a destructor cannot await, and the caller's runtime may be
        // single-threaded: use a helper thread with its own runtime.
        let outcome = thread::spawn(move || -> Result<(), sqlx::Error> {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(sqlx::Error::Io)?;
            rt.block_on(force_drop_database(&options, &name))
        })
        .join();
        match outcome {
            Ok(Ok(())) => {}
            Ok(Err(e)) => report(&format!("could not drop database {}: {e}", self.name)),
            Err(_) => report(&format!("the drop thread for {} panicked", self.name)),
        }
    }
}

#[allow(clippy::print_stderr)] // a destructor has no other channel
fn report(message: &str) {
    eprintln!("wrapt-testkit: {message}");
}
