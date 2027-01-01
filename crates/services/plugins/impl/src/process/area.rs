//! The plugin's place in the database: a schema, the role that owns it and a login.
//!
//! * The owner role (`harness_<namespace>`) owns the schema and nothing else. It may point at the
//!   ids of people and projects, and may not read them.
//! * The login may act as the owner. Its password is new for each start and is never saved. Roles
//!   belong to the whole database server, so the login's name depends on the database: two
//!   installations on one server do not change each other's passwords.
//! * A migration runs in a session of that login, so it cannot get back to a stronger role.

use sha2::Digest as _;
use sqlx::error::DatabaseError;
use sqlx::postgres::PgConnectOptions;
use sqlx::{AssertSqlSafe, ConnectOptions as _, Connection as _, PgConnection};
use wrapt_config::Secret;

use super::problem::Problem;

#[derive(Debug, Clone)]
pub(crate) struct Area {
    schema: String,
    owner: String,
    login: String,
}

/// What the database says counts as words of the plugin: it may quote the plugin's SQL and data.
fn failed(doing: &str) -> impl Fn(sqlx::Error) -> Problem + '_ {
    move |e| {
        let code = e.as_database_error().and_then(DatabaseError::code);
        // Somebody's own Postgres: the one that Wrapt brings allows 300.
        let advice = if code.as_deref() == Some("53300") {
            ". The database lets nobody else in: `max_connections` of your Postgres has to be at \
             least 300, and neither the database nor this login may have a lower limit of its own"
        } else {
            ""
        };
        match &code {
            Some(code) => Problem::with(format!("{doing} failed ({code}){advice}"), e),
            None => format!("{doing} failed: {e}").into(),
        }
    }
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
    // made by the migrator itself. Notices name the plugin's tables and would go into the server's
    // log.
    run(
        &mut conn,
        "DO $$ BEGIN \
           IF NOT has_database_privilege('harness_migrator', current_database(), 'CREATE') THEN \
             EXECUTE format('GRANT CREATE ON DATABASE %I TO harness_migrator', current_database()); \
           END IF; \
         END $$; \
         SET ROLE harness_migrator; SET lock_timeout = '10s'; \
         SET client_min_messages = error",
    )
    .await
    .map_err(failed("acting as the migrator"))?;
    Ok(conn)
}

/// Why the migrations of a package did not run.
#[derive(Debug)]
pub(crate) struct NotMigrated {
    pub problem: Problem,
    /// Whether it is certain that nothing of them is in the database.
    pub nothing_saved: bool,
}

impl From<Problem> for NotMigrated {
    fn from(problem: Problem) -> Self {
        Self {
            problem,
            nothing_saved: true,
        }
    }
}

/// A word that nobody can guess.
fn random() -> Result<String, Problem> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| format!("no random numbers: {e}"))?;
    Ok(bytes.iter().fold(String::new(), |mut text, b| {
        use std::fmt::Write as _;
        let _ = write!(text, "{b:02x}");
        text
    }))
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

    /// Refuses when the schema's name is in use by something that is not this plugin.
    pub(crate) async fn is_own(&self, conn: &mut PgConnection) -> Result<(), Problem> {
        let taken: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_namespace WHERE nspname = $1 \
             AND pg_get_userbyid(nspowner) <> $2)",
        )
        .bind(&self.schema)
        .bind(&self.owner)
        .fetch_one(conn)
        .await
        .map_err(failed("reading the schemas"))?;
        if taken {
            return Err(format!(
                "the database schema {:?} belongs to something else",
                self.schema
            )
            .into());
        }
        Ok(())
    }

    /// Creates the area. What an interrupted installation left is removed first.
    pub(crate) async fn create(&self, conn: &mut PgConnection) -> Result<(), Problem> {
        self.drop(conn).await?;
        let mut tx = conn.begin().await.map_err(failed("a transaction"))?;
        self.create_roles(&mut tx).await?;
        self.create_schema(&mut tx).await?;
        tx.commit().await.map_err(failed("a transaction"))
    }

    /// The part of [`create`](Self::create) that needs no table of Wrapt.
    pub(crate) async fn create_roles(&self, conn: &mut PgConnection) -> Result<(), Problem> {
        let Self { owner, login, .. } = self;
        run(
            conn,
            format!(
                "DO $$ BEGIN \
                   IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = '{owner}') THEN \
                     CREATE ROLE \"{owner}\" NOLOGIN; \
                   END IF; \
                 END $$; \
                 CREATE ROLE \"{login}\" NOLOGIN; \
                 GRANT \"{owner}\", \"{login}\" TO harness_migrator WITH INHERIT FALSE, SET TRUE; \
                 GRANT \"{owner}\" TO \"{login}\" WITH INHERIT FALSE, SET TRUE"
            ),
        )
        .await
        .map_err(failed("creating the plugin's roles in the database"))
    }

    /// The empty schema, with what its owner may point at.
    pub(crate) async fn create_schema(&self, conn: &mut PgConnection) -> Result<(), Problem> {
        let Self { schema, owner, .. } = self;
        run(
            conn,
            format!(
                "CREATE SCHEMA \"{schema}\" AUTHORIZATION \"{owner}\"; \
                 GRANT USAGE ON SCHEMA identity, projects TO \"{owner}\"; \
                 GRANT REFERENCES (id) ON identity.\"user\", projects.project TO \"{owner}\""
            ),
        )
        .await
        .map_err(failed("creating the plugin's place in the database"))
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
        self.is_own(conn).await?;
        self.adopt_owner(conn).await?;
        self.end_sessions(conn).await?;
        let mut tx = conn.begin().await.map_err(failed("a transaction"))?;
        let doing = "removing the plugin's place in the database";
        for role in [&self.login, &self.owner] {
            // What the owner role was given outside the schema, by the role that gave it. An
            // instance that is being emptied may have lost those tables already.
            let given = if role == &self.owner {
                [("identity", "\"user\""), ("projects", "project")]
                    .map(|(schema, table)| {
                        format!(
                            "DO $$ BEGIN IF to_regclass('{schema}.{table}') IS NOT NULL THEN \
                               REVOKE REFERENCES (id) ON {schema}.{table} FROM \"{role}\"; \
                               REVOKE USAGE ON SCHEMA {schema} FROM \"{role}\"; \
                             END IF; END $$; "
                        )
                    })
                    .concat()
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
        let password = random()?;
        run(
            conn,
            format!("ALTER ROLE \"{}\" LOGIN PASSWORD '{password}'", self.login),
        )
        .await
        .map_err(failed("opening the plugin's database login"))?;
        let address = self.address(migrator, &password)?;
        if let Err(problem) = self.is_itself(&address).await {
            self.end_sessions(conn).await?;
            return Err(problem);
        }
        Ok(address)
    }

    /// The database address of the plugin's login. Of the migrator's address it has only where the
    /// database is and how to trust the server: the rest of that address can hold the migrator's
    /// own login, also in its query.
    fn address(&self, migrator: &Secret, password: &str) -> Result<Secret, Problem> {
        const AUTHORITY: [&str; 3] = ["sslrootcert", "ssl-root-cert", "ssl-ca"];
        let unusable = || "the database address of the migrator is not usable".to_owned();
        let own = url::Url::parse(migrator.expose()).map_err(|_| unusable())?;
        let options: PgConnectOptions = migrator.expose().parse().map_err(|_| unusable())?;
        let database = options.get_database().unwrap_or_default().to_owned();
        let all = options
            .username(&self.login)
            .password(password)
            .to_url_lossy();
        let mut url = all.clone();
        url.path_segments_mut()
            .map_err(|()| unusable())?
            .clear()
            .push(&database);
        url.set_query(None);
        for (name, value) in all.query_pairs() {
            if name == "hostaddr" || name == "sslmode" {
                url.query_pairs_mut().append_pair(&name, &value);
            }
        }
        // `to_url_lossy` does not give this one in a form that can be read again. The server takes
        // it from its address or its environment, and the program sees neither.
        let authority = own
            .query_pairs()
            .filter(|(name, _)| AUTHORITY.contains(&&**name))
            .last()
            .map(|(_, value)| value.into_owned())
            .or_else(|| std::env::var("PGSSLROOTCERT").ok());
        if let Some(authority) = authority {
            // A file, or the certificate itself. The program starts in a folder of its own.
            let file = (!authority.contains("-----BEGIN"))
                .then(|| std::path::absolute(&authority).ok())
                .flatten();
            let value = file.map_or(authority, |f| f.to_string_lossy().into_owned());
            url.query_pairs_mut().append_pair("sslrootcert", &value);
        }
        Ok(Secret::new(String::from(url)))
    }

    /// Whether who connects with `address` is the plugin's login and nobody else, before a program
    /// gets it.
    async fn is_itself(&self, address: &Secret) -> Result<(), Problem> {
        let doing = "trying the plugin's database login";
        let options: PgConnectOptions = address
            .expose()
            .parse()
            .map_err(|_| "the plugin's database address is not usable".to_owned())?;
        let mut conn = options
            .disable_statement_logging()
            .connect()
            .await
            .map_err(failed(doing))?;
        let itself: bool = sqlx::query_scalar("SELECT session_user = $1 AND current_user = $1")
            .bind(&self.login)
            .fetch_one(&mut conn)
            .await
            .map_err(failed(doing))?;
        let _ = conn.close().await;
        if itself {
            Ok(())
        } else {
            Err("the database gives the plugin's login another role".into())
        }
    }

    /// Applies the package's new migrations, all of them or none.
    pub(crate) async fn migrate(
        &self,
        plugin: &Secret,
        package: &std::path::Path,
    ) -> Result<(), NotMigrated> {
        let folder = package.join("migrations");
        if !folder.is_dir() {
            return Ok(());
        }
        let doing = "a migration of the plugin";
        let mut migrator = sqlx::migrate::Migrator::new(folder)
            .await
            .map_err(|e| Problem::with(format!("{doing} cannot be read"), e))?;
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
            .map_err(|_| Problem::from("the plugin's database address is not usable"))?;
        let mut conn = options.connect().await.map_err(failed(doing))?;
        let mut tx = conn.begin().await.map_err(failed(doing))?;
        // Only this transaction knows the mark. If a migration ended it, although the check of the
        // package should have found that, the mark is gone, and a part of the work is saved.
        let mark = format!("mark_{}", &random()?[..16]);
        run(
            &mut tx,
            format!(
                "SET LOCAL ROLE \"{}\"; SET LOCAL lock_timeout = '10s'; SAVEPOINT {mark}",
                self.owner
            ),
        )
        .await
        .map_err(failed(doing))?;
        let ran = migrator.run_direct(None, &mut *tx, false).await;
        let to = if ran.is_ok() {
            "RELEASE"
        } else {
            "ROLLBACK TO"
        };
        let whole = run(&mut tx, format!("{to} SAVEPOINT {mark}")).await;
        let saved = |problem| NotMigrated {
            problem,
            nothing_saved: false,
        };
        match (ran, whole) {
            (Ok(()), Ok(())) => tx.commit().await.map_err(|e| saved(failed(doing)(e))),
            (Err(e), Ok(())) => {
                let _ = tx.rollback().await;
                Err(Problem::with(format!("{doing} failed"), e).into())
            }
            (Err(e), Err(_)) => Err(saved(Problem::with(format!("{doing} failed"), e))),
            (Ok(()), Err(e)) => Err(saved(Problem::with(
                format!("{doing} ended the transaction"),
                e,
            ))),
        }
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

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use wrapt_testkit::TestDb;

    use super::*;

    /// A plugin's area in a new database. Roles belong to the whole server, so every test has a
    /// plugin id of its own.
    struct Place {
        test: TestDb,
        area: Area,
        migrator: Secret,
        conn: PgConnection,
    }

    impl Place {
        async fn new(id: &str) -> Self {
            Self::with_query(id, |_| String::new()).await
        }

        /// `query`: what else the address of the migrator says.
        async fn with_query(id: &str, query: impl Fn(&url::Url) -> String) -> Self {
            let test = TestDb::new().await.unwrap();
            let mut url = url::Url::parse(&test.url_with_password()).unwrap();
            let query = query(&url);
            url.set_query((!query.is_empty()).then_some(&query));
            let migrator = Secret::new(String::from(url));
            let area = Area::of(id, &migrator);
            let mut conn = admin(&migrator).await.unwrap();
            area.create(&mut conn).await.unwrap();
            Self {
                test,
                area,
                migrator,
                conn,
            }
        }

        async fn open(&mut self) -> Result<Secret, Problem> {
            self.area.open(&mut self.conn, &self.migrator).await
        }

        /// Roles outlive the database of the test.
        async fn leave(mut self) {
            self.area.drop(&mut self.conn).await.unwrap();
        }
    }

    #[tokio::test]
    async fn the_plugin_gets_nothing_of_the_migrators_own_login() {
        let mut place = Place::with_query("area-login", |own| {
            format!(
                "user={}&password={}&options=-c%20search_path%3Didentity&application_name=wrapt\
                 &sslmode=disable",
                own.username(),
                // A server that trusts everybody has none, and does not look at it.
                own.password().unwrap_or("none")
            )
        })
        .await;
        let address = place.open().await.unwrap();
        let url = url::Url::parse(address.expose()).unwrap();
        assert_eq!(url.username(), place.area.login());
        assert_eq!(url.query(), Some("sslmode=disable"));
        let options: PgConnectOptions = address.expose().parse().unwrap();
        let mut conn = options.connect().await.unwrap();
        let who: (String, String) = sqlx::query_as("SELECT session_user::text, current_user::text")
            .fetch_one(&mut conn)
            .await
            .unwrap();
        let login = place.area.login().to_owned();
        assert_eq!(who, (login.clone(), login));
        conn.close().await.unwrap();
        place.leave().await;
    }

    #[test]
    fn the_address_says_where_the_database_is_and_how_to_trust_it() {
        let address = |migrator: &str| {
            let migrator = Secret::new(migrator.to_owned());
            let area = Area::of("counters", &migrator);
            let text = area.address(&migrator, "new").unwrap().expose().to_owned();
            text.replace(area.login(), "LOGIN")
        };
        assert_eq!(
            address(
                "postgres://maya:old@db.example:6543/wrapt?sslmode=verify-full\
                 &sslrootcert=/etc/ca.pem&sslcert=/etc/maya.pem&sslkey=/etc/maya.key"
            ),
            "postgres://LOGIN:new@db.example:6543/wrapt?sslmode=verify-full\
             &sslrootcert=%2Fetc%2Fca.pem"
        );
        assert_eq!(
            address("postgres://maya@%2Frun%2Fpostgres/wrapt?dbname=the%20other&sslmode=disable"),
            "postgres://LOGIN:new@%2Frun%2Fpostgres:5432/the%20other?sslmode=disable"
        );
    }

    /// Runs one migration as it is, without the check that its package has passed.
    async fn migrate(place: &mut Place, sql: &str) -> Result<(), NotMigrated> {
        let address = place.open().await.unwrap();
        let package = tempfile::tempdir().unwrap();
        let folder = package.path().join("migrations");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("20270101120000_a_table.sql"), sql).unwrap();
        place.area.migrate(&address, package.path()).await
    }

    async fn has_table(place: &Place) -> bool {
        sqlx::query_scalar("SELECT to_regclass('area_migrate.thing') IS NOT NULL")
            .fetch_one(place.test.admin())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn it_is_known_whether_a_failed_migration_saved_something() {
        let mut place = Place::new("area-migrate").await;
        let table = "CREATE TABLE area_migrate.thing (id integer);";
        for (sql, saved) in [
            (format!("{table} SELECT 1 / 0;"), false),
            (format!("{table} ROLLBACK;"), false),
            (format!("{table} COMMIT; SELECT 1 / 0;"), true),
            (format!("{table} COMMIT;"), true),
            // The same as before, and a new transaction for whoever asks afterwards.
            (format!("{table} COMMIT; BEGIN;"), true),
            (format!("{table} COMMIT; BEGIN; SAVEPOINT mark;"), true),
        ] {
            let failed = migrate(&mut place, &sql).await.unwrap_err();
            assert_eq!(has_table(&place).await, saved, "{sql}: {failed:?}");
            // Only one side of a mistake is harmless: then the data is put back for nothing.
            assert!(!(failed.nothing_saved && saved), "{sql}: {failed:?}");
            place.area.empty(&mut place.conn).await.unwrap();
        }
        let failed = migrate(&mut place, "SELECT 1 / 0;").await.unwrap_err();
        assert!(failed.nothing_saved, "{failed:?}");
        migrate(&mut place, table).await.unwrap();
        assert!(has_table(&place).await);
        place.leave().await;
    }

    /// Somebody's own Postgres can have fewer connections than Wrapt and its plugins take.
    #[tokio::test]
    async fn a_database_without_a_free_connection_says_what_to_do() {
        let mut place = Place::new("area-full").await;
        // The same refusal (SQLSTATE 53300) as of a full server, for this login alone.
        let sql = format!("ALTER ROLE \"{}\" CONNECTION LIMIT 0", place.area.login());
        run(&mut place.test.admin().acquire().await.unwrap(), sql)
            .await
            .unwrap();
        let problem = place.open().await.map(drop).unwrap_err().to_string();
        assert!(problem.contains("`max_connections`"), "{problem}");
        assert!(problem.contains("limit of its own"), "{problem}");
        place.leave().await;
    }

    #[tokio::test]
    async fn a_login_that_is_somebody_else_in_the_database_is_not_handed_out() {
        let mut place = Place::new("area-role").await;
        let sql = format!(
            "ALTER ROLE \"{}\" SET role = '{}'",
            place.area.login(),
            place.area.owner()
        );
        run(&mut place.test.admin().acquire().await.unwrap(), sql)
            .await
            .unwrap();
        let problem = place.open().await.map(drop).unwrap_err().to_string();
        assert!(problem.contains("another role"), "{problem}");
        let closed: bool =
            sqlx::query_scalar("SELECT NOT rolcanlogin FROM pg_roles WHERE rolname = $1")
                .bind(place.area.login())
                .fetch_one(place.test.admin())
                .await
                .unwrap();
        assert!(closed);
        place.leave().await;
    }
}
