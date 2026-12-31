//! The plugin's place in the database: a schema, the role that owns it and a login.
//!
//! * The owner role (`harness_<namespace>`) owns the schema and nothing else. It may point at the
//!   ids of people and projects, and may not read them.
//! * The login may act as the owner. Its password is new for each start and is never saved. Roles
//!   belong to the whole database server, so the login's name depends on the database: two
//!   installations on one server do not change each other's passwords.
//! * A migration runs in a session of that login, so it cannot get back to a stronger role.

use sha2::Digest as _;
use sqlx::postgres::PgConnectOptions;
use sqlx::{AssertSqlSafe, ConnectOptions as _, Connection as _, PgConnection};
use wrapt_config::Secret;

/// What went wrong, in words an administrator can use.
pub(crate) type Problem = String;

#[derive(Debug, Clone)]
pub(crate) struct Area {
    schema: String,
    owner: String,
    login: String,
}

fn failed(doing: &str) -> impl Fn(sqlx::Error) -> Problem + '_ {
    move |e| format!("{doing} failed: {e}")
}

/// A connection that may create roles.
pub(crate) async fn admin(url: &Secret) -> Result<PgConnection, Problem> {
    let options: PgConnectOptions = url
        .expose()
        .parse()
        .map_err(|_| "the database address of the migrator is not usable".to_owned())?;
    let mut conn = options
        .disable_statement_logging()
        .connect()
        .await
        .map_err(failed("connecting as the migrator"))?;
    // Where another login runs the migrations, it made the schemas so far. A plugin's schema is
    // made by the migrator itself.
    run(
        &mut conn,
        "DO $$ BEGIN \
           IF NOT has_database_privilege('harness_migrator', current_database(), 'CREATE') THEN \
             EXECUTE format('GRANT CREATE ON DATABASE %I TO harness_migrator', current_database()); \
           END IF; \
         END $$; \
         SET ROLE harness_migrator; SET lock_timeout = '10s'",
    )
    .await
    .map_err(failed("acting as the migrator"))?;
    Ok(conn)
}

async fn run(conn: &mut PgConnection, sql: impl Into<String>) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(AssertSqlSafe(sql.into()))
        .execute(conn)
        .await
        .map(drop)
}

impl Area {
    /// The area of a plugin in the database that `migrator` names. Every name comes from the id,
    /// whose form the manifest's check guarantees (`[a-z][a-z0-9-]*`), so the double quotes below
    /// are enough.
    pub(crate) fn of(id: &str, migrator: &Secret) -> Self {
        let schema = id.replace('-', "_");
        let database = migrator
            .expose()
            .parse::<PgConnectOptions>()
            .ok()
            .and_then(|o| o.get_database().map(str::to_owned))
            .unwrap_or_default();
        let mark = sha2::Sha256::digest(format!("{database}:{id}"));
        // At most 63 characters: 8, 8, 1 and the longest id with 46.
        let login = format!(
            "wrapt_p_{:02x}{:02x}{:02x}{:02x}_{schema}",
            mark[0], mark[1], mark[2], mark[3]
        );
        Self {
            owner: format!("harness_{schema}"),
            login,
            schema,
        }
    }

    /// Whether the schema is there.
    pub(crate) async fn exists(&self, conn: &mut PgConnection) -> Result<bool, Problem> {
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_namespace WHERE nspname = $1)")
            .bind(&self.schema)
            .fetch_one(conn)
            .await
            .map_err(failed("reading the schemas"))
    }

    pub(crate) fn schema(&self) -> &str {
        &self.schema
    }

    pub(crate) fn owner(&self) -> &str {
        &self.owner
    }

    pub(crate) fn login(&self) -> &str {
        &self.login
    }

    /// Whether the schema's name is in use by something that is not this plugin.
    async fn taken(&self, conn: &mut PgConnection) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_namespace WHERE nspname = $1 \
             AND pg_get_userbyid(nspowner) <> $2)",
        )
        .bind(&self.schema)
        .bind(&self.owner)
        .fetch_one(conn)
        .await
    }

    /// Creates the area. What an interrupted installation left is removed first.
    pub(crate) async fn create(&self, conn: &mut PgConnection) -> Result<(), Problem> {
        let Self {
            schema,
            owner,
            login,
        } = self;
        self.drop(conn).await?;
        let mut tx = conn.begin().await.map_err(failed("a transaction"))?;
        run(
            &mut tx,
            format!(
                "DO $$ BEGIN \
                   IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = '{owner}') THEN \
                     CREATE ROLE \"{owner}\" NOLOGIN; \
                   END IF; \
                 END $$; \
                 CREATE ROLE \"{login}\" NOLOGIN; \
                 GRANT \"{owner}\", \"{login}\" TO harness_migrator WITH INHERIT FALSE, SET TRUE; \
                 GRANT \"{owner}\" TO \"{login}\" WITH INHERIT FALSE, SET TRUE; \
                 CREATE SCHEMA \"{schema}\" AUTHORIZATION \"{owner}\"; \
                 GRANT USAGE ON SCHEMA identity, projects TO \"{owner}\"; \
                 GRANT REFERENCES (id) ON identity.\"user\", projects.project TO \"{owner}\""
            ),
        )
        .await
        .map_err(failed("creating the plugin's place in the database"))?;
        tx.commit().await.map_err(failed("a transaction"))
    }

    /// Creates the extensions the schema needs. The manifest's check allows only names from a list
    /// Wrapt knows, and each of them may be created without a superuser.
    pub(crate) async fn extensions(
        &self,
        conn: &mut PgConnection,
        names: &[String],
    ) -> Result<(), Problem> {
        for name in names {
            run(
                conn,
                format!("CREATE EXTENSION IF NOT EXISTS \"{name}\" WITH SCHEMA public"),
            )
            .await
            .map_err(failed("creating an extension of the database"))?;
        }
        Ok(())
    }

    /// Removes the schema, both roles and every right they have. Nothing happens when they are
    /// not there. The owner role stays while another database of the server uses it.
    ///
    /// # Errors
    /// Also when the schema belongs to somebody else: then nothing is touched.
    pub(crate) async fn drop(&self, conn: &mut PgConnection) -> Result<(), Problem> {
        if self
            .taken(conn)
            .await
            .map_err(failed("reading the schemas"))?
        {
            return Err(format!(
                "the database schema {:?} belongs to something else",
                self.schema
            ));
        }
        self.adopt_owner(conn).await?;
        self.end_sessions(conn).await?;
        let mut tx = conn.begin().await.map_err(failed("a transaction"))?;
        let doing = "removing the plugin's place in the database";
        for role in [&self.login, &self.owner] {
            // What the owner role was given outside the schema, by the role that gave it.
            let given = if role == &self.owner {
                format!(
                    "REVOKE REFERENCES (id) ON identity.\"user\", projects.project FROM \"{role}\"; \
                     REVOKE USAGE ON SCHEMA identity, projects FROM \"{role}\"; "
                )
            } else {
                String::new()
            };
            let exists: bool =
                sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = $1)")
                    .bind(role)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(failed(doing))?;
            if exists {
                // `DROP OWNED` as the role itself: it drops the schema with everything in it.
                run(
                    &mut tx,
                    format!(
                        "{given}SET LOCAL ROLE \"{role}\"; DROP OWNED BY \"{role}\" CASCADE; \
                         SET LOCAL ROLE harness_migrator; \
                         DO $$ BEGIN DROP ROLE \"{role}\"; \
                         EXCEPTION WHEN dependent_objects_still_exist THEN NULL; END $$"
                    ),
                )
                .await
                .map_err(failed(doing))?;
            }
        }
        tx.commit().await.map_err(failed("a transaction"))
    }

    /// The owner role of one of our plugins may be there from a build that contained the plugin, in
    /// this database or in another of the same server. Where another login ran that build's
    /// migrations it made the role, and lets the migrator decide about it from here on.
    async fn adopt_owner(&self, conn: &mut PgConnection) -> Result<(), Problem> {
        let owner = &self.owner;
        run(
            conn,
            format!(
                "RESET ROLE; \
                 DO $$ BEGIN \
                   IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = '{owner}') AND NOT \
                     pg_has_role('harness_migrator', '{owner}', 'MEMBER WITH ADMIN OPTION') THEN \
                     GRANT \"{owner}\" TO harness_migrator WITH ADMIN OPTION; \
                   END IF; \
                 END $$; \
                 SET ROLE harness_migrator"
            ),
        )
        .await
        .map_err(failed("taking over the role that owns the plugin's schema"))
    }

    /// Ends what is still connected as the plugin, and closes the login until the next start.
    /// An old program that a crash of the server left behind must not write beside a new one.
    pub(crate) async fn end_sessions(&self, conn: &mut PgConnection) -> Result<(), Problem> {
        let doing = "closing the plugin's database login";
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = $1)")
                .bind(&self.login)
                .fetch_one(&mut *conn)
                .await
                .map_err(failed(doing))?;
        if !exists {
            return Ok(());
        }
        let login = &self.login;
        run(
            conn,
            format!(
                "ALTER ROLE \"{login}\" NOLOGIN PASSWORD NULL; \
                 SET ROLE \"{login}\"; \
                 SELECT pg_terminate_backend(pid, 5000) FROM pg_stat_activity \
                 WHERE usename = '{login}' AND pid <> pg_backend_pid(); \
                 SET ROLE harness_migrator"
            ),
        )
        .await
        .map_err(failed(doing))
    }

    /// Opens the login with a new password and gives its database address.
    pub(crate) async fn open(
        &self,
        conn: &mut PgConnection,
        migrator: &Secret,
    ) -> Result<Secret, Problem> {
        self.end_sessions(conn).await?;
        let mut bytes = [0_u8; 32];
        getrandom::fill(&mut bytes).map_err(|e| format!("no random numbers: {e}"))?;
        let password = bytes.iter().fold(String::new(), |mut text, b| {
            use std::fmt::Write as _;
            let _ = write!(text, "{b:02x}");
            text
        });
        run(
            conn,
            format!("ALTER ROLE \"{}\" LOGIN PASSWORD '{password}'", self.login),
        )
        .await
        .map_err(failed("opening the plugin's database login"))?;
        let mut url = url::Url::parse(migrator.expose())
            .map_err(|_| "the database address of the migrator is not a URL".to_owned())?;
        url.set_username(&self.login)
            .and_then(|()| url.set_password(Some(&password)))
            .map_err(|()| "the database address of the migrator has no host".to_owned())?;
        Ok(Secret::new(String::from(url)))
    }

    /// The versions of the migrations the schema has.
    pub(crate) async fn applied(&self, conn: &mut PgConnection) -> Result<Vec<i64>, Problem> {
        let doing = "reading the plugin's migrations";
        let mut tx = conn.begin().await.map_err(failed(doing))?;
        run(&mut tx, format!("SET LOCAL ROLE \"{}\"", self.owner))
            .await
            .map_err(failed(doing))?;
        let table = format!("\"{}\"._sqlx_migrations", self.schema);
        let exists: bool = sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
            .bind(&table)
            .fetch_one(&mut *tx)
            .await
            .map_err(failed(doing))?;
        if !exists {
            return Ok(Vec::new());
        }
        sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT version FROM {table} WHERE success ORDER BY version"
        )))
        .fetch_all(&mut *tx)
        .await
        .map_err(failed(doing))
    }

    /// Applies the package's new migrations, all of them or none.
    pub(crate) async fn migrate(
        &self,
        plugin: &Secret,
        package: &std::path::Path,
    ) -> Result<(), Problem> {
        let folder = package.join("migrations");
        if !folder.is_dir() {
            return Ok(());
        }
        let doing = "a migration of the plugin";
        let mut migrator = sqlx::migrate::Migrator::new(folder)
            .await
            .map_err(|e| format!("{doing} cannot be read: {e}"))?;
        migrator.dangerous_set_table_name(format!("{}._sqlx_migrations", self.schema));
        migrator
            // The transaction below is the only one that changes this schema.
            .set_locking(false)
            // After an update that was taken back without its data, the schema knows more
            // migrations than the older package has.
            .set_ignore_missing(true);
        let options: PgConnectOptions = plugin
            .expose()
            .parse()
            .map_err(|_| "the plugin's database address is not usable".to_owned())?;
        let mut conn = options.connect().await.map_err(failed(doing))?;
        let mut tx = conn.begin().await.map_err(failed(doing))?;
        run(
            &mut tx,
            format!(
                "SET LOCAL ROLE \"{}\"; SET LOCAL lock_timeout = '10s'",
                self.owner
            ),
        )
        .await
        .map_err(failed(doing))?;
        migrator
            .run_direct(None, &mut *tx, false)
            .await
            .map_err(|e| format!("{doing} failed: {e}"))?;
        tx.commit().await.map_err(failed(doing))
    }

    /// Empties the area before a dump is restored into it.
    pub(crate) async fn empty(&self, conn: &mut PgConnection) -> Result<(), Problem> {
        let Self { schema, owner, .. } = self;
        run(
            conn,
            format!(
                "SET ROLE \"{owner}\"; DROP SCHEMA IF EXISTS \"{schema}\" CASCADE; \
                 SET ROLE harness_migrator; \
                 CREATE SCHEMA \"{schema}\" AUTHORIZATION \"{owner}\""
            ),
        )
        .await
        .map_err(failed("emptying the plugin's schema"))
    }
}
