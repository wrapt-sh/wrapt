//! Per-plugin login roles and pools (ADR-0115, PL1b-2 section 3.4). Needs
//! `WRAPT_TEST_DATABASE_URL`.
//!
//! Roles are cluster-wide, so every test uses plugin and schema names of its own (a tag), and the
//! tests that turn a plugin role into a login role (`ALTER ROLE ... LOGIN PASSWORD`, test
//! database only) put it back to `NOLOGIN` at the end.

// Test helpers outside #[test] functions also unwrap: a failing helper must fail the test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use sqlx::{AssertSqlSafe, query_scalar, raw_sql};
use wrapt_config::Secret;
use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_db::migrate::{
    MigrationOrder, MigrationPlan, MigratorSpec, VersionCheckError, VersionProblem, check_versions,
    run_all,
};
use wrapt_db::{Db, DbConfig, DbError, PluginPoolConfig, ProcessKind, Schema, Tx, plugin_role};
use wrapt_testkit::{TestDb, manual_clock, user_ctx};

const PASSWORD: &str = "plr-test-pw";

/// The fixture of one test: plugin `<tag>-a` owns schemas `fx_plr_<tag>_a1` and
/// `fx_plr_<tag>_a2`, plugin `<tag>-b` owns `fx_plr_<tag>_b`.
struct Fx {
    tag: &'static str,
}

impl Fx {
    fn plugin_a(&self) -> String {
        format!("fxplr-{}-a", self.tag)
    }
    fn plugin_b(&self) -> String {
        format!("fxplr-{}-b", self.tag)
    }
    fn schema(&self, suffix: &str) -> Schema {
        Schema::parse(&format!("fx_plr_{}_{suffix}", self.tag)).unwrap()
    }
    fn order(&self) -> MigrationOrder {
        let (a, b) = (self.plugin_a(), self.plugin_b());
        let t = self.tag;
        MigrationOrder::from_toml(&format!(
            "[[migrator]]\nschema = \"fx_plr_{t}_a1\"\ncrate = \"wrapt-fixture-plr-{t}-a1\"\npath = \"p/a1\"\nplugin = \"{a}\"\n\
             [[migrator]]\nschema = \"fx_plr_{t}_a2\"\ncrate = \"wrapt-fixture-plr-{t}-a2\"\npath = \"p/a2\"\nplugin = \"{a}\"\n\
             [[migrator]]\nschema = \"fx_plr_{t}_b\"\ncrate = \"wrapt-fixture-plr-{t}-b\"\npath = \"p/b\"\nplugin = \"{b}\"\n"
        ))
        .unwrap()
    }
    fn plan(&self) -> MigrationPlan {
        let t = self.tag;
        let spec = |suffix: &str| {
            let schema = self.schema(suffix);
            let sql = format!(
                "SET lock_timeout = '5s';\nCREATE TABLE fx_plr_{t}_{suffix}.item (id int PRIMARY KEY);\n-- plr"
            );
            MigratorSpec::from_migrations(
                schema,
                &format!("wrapt-fixture-plr-{t}-{}", suffix.replace('_', "-")),
                &[(1, &sql)],
            )
        };
        MigrationPlan::new(&self.order(), [spec("a1"), spec("a2"), spec("b")]).unwrap()
    }
    fn role(&self, plugin: &str) -> String {
        plugin_role(plugin)
    }
}

async fn scalar_strings(test: &TestDb, sql: &str) -> Vec<String> {
    query_scalar(AssertSqlSafe(sql.to_owned()))
        .fetch_all(test.admin())
        .await
        .unwrap()
}

async fn admin(test: &TestDb, sql: &str) {
    raw_sql(AssertSqlSafe(sql.to_owned()))
        .execute(test.admin())
        .await
        .unwrap();
}

/// The URL of `test`'s database with `role` and the test password as the login.
fn url_as(test: &TestDb, role: &str) -> Secret {
    let url = test.url_with_password();
    let (scheme, rest) = url.split_once("://").unwrap();
    let (_, host) = rest.rsplit_once('@').unwrap();
    Secret::new(format!("{scheme}://{role}:{PASSWORD}@{host}"))
}

async fn enable_login(test: &TestDb, role: &str) {
    admin(
        test,
        &format!("ALTER ROLE \"{role}\" LOGIN PASSWORD '{PASSWORD}'"),
    )
    .await;
}

async fn disable_login(test: &TestDb, role: &str) {
    admin(
        test,
        &format!("ALTER ROLE \"{role}\" NOLOGIN PASSWORD NULL"),
    )
    .await;
}

fn config(pools: &[(&str, Secret, u32)]) -> DbConfig {
    let mut cfg = DbConfig::new(Secret::new("unused"));
    cfg.acquire_timeout_ms = 300;
    for (plugin, url, max) in pools {
        cfg.plugin_pools.insert(
            (*plugin).to_owned(),
            PluginPoolConfig {
                url: Secret::new(url.expose()),
                max_connections: *max,
            },
        );
    }
    cfg
}

async fn connect(test: &TestDb, fx: &Fx, cfg: &DbConfig) -> Result<Db, DbError> {
    Db::connect_with_order(
        test.connect_options(),
        cfg,
        ProcessKind::Server,
        &fx.order(),
    )
    .await
}

#[test]
fn the_role_name_replaces_hyphens() {
    assert_eq!(plugin_role("ab-tests"), "workplace_plugin_ab_tests");
    assert_eq!(plugin_role("tasks"), "workplace_plugin_tasks");
}

#[test]
fn the_order_file_names_the_plugin_of_a_schema_and_rejects_a_bad_id() {
    let order = MigrationOrder::declared().unwrap();
    let tasks = order
        .entries()
        .iter()
        .find(|e| e.schema.name() == "tasks")
        .unwrap();
    assert_eq!(tasks.plugin.as_deref(), Some("tasks"));
    let identity = order
        .entries()
        .iter()
        .find(|e| e.schema.name() == "identity")
        .unwrap();
    assert_eq!(identity.plugin, None);
    let err = MigrationOrder::from_toml(
        "[[migrator]]\nschema = \"x\"\ncrate = \"c\"\npath = \"p\"\nplugin = \"Bad Id\"\n",
    )
    .unwrap_err();
    assert!(err.to_string().contains("Bad Id"), "{err}");
}

#[test]
fn the_config_section_parses_and_is_optional() {
    let plain: DbConfig = toml::from_str("url = \"postgres://h@db.example/x\"").unwrap();
    assert!(plain.plugin_pools.is_empty());
    assert_eq!(plain.connections_budget, None);
    let full: DbConfig = toml::from_str(
        "url = \"postgres://h@db.example/x\"\nconnections_budget = 80\n\
         [plugin_pools.tasks]\nurl = \"postgres://workplace_plugin_tasks:pw-9@db.example/x\"\nmax_connections = 5\n",
    )
    .unwrap();
    assert_eq!(full.connections_budget, Some(80));
    assert_eq!(full.plugin_pools["tasks"].max_connections, 5);
    assert!(!format!("{full:?}").contains("pw-9"));
}

#[test]
fn the_budget_counts_main_lookup_ddl_listener_and_plugin_pools() {
    // Server: main 30 + lookup 4 + DDL 2 + listener 8 = 44; two plugin pools add 5 + 7.
    let url = Secret::new("postgres://x@db.example/x");
    let mut cfg = config(&[("tasks", Secret::new(url.expose()), 5), ("notes", url, 7)]);
    cfg.connections_budget = Some(56);
    cfg.check_budget(ProcessKind::Server).unwrap();
    cfg.connections_budget = Some(55);
    let err = cfg.check_budget(ProcessKind::Server).unwrap_err();
    let text = err.to_string();
    assert!(matches!(err, DbError::ConnectionBudget { .. }), "{text}");
    assert!(text.contains("56") && text.contains("55"), "{text}");
    // Unset: nothing is checked.
    cfg.connections_budget = None;
    cfg.check_budget(ProcessKind::Server).unwrap();
}

#[tokio::test]
async fn a_plugin_role_exists_and_is_a_member_of_only_its_schema_roles() {
    let fx = Fx { tag: "r" };
    let test = TestDb::with_plan(&fx.plan()).await.unwrap();
    let role = fx.role(&fx.plugin_a());
    let attrs: Vec<(bool, bool, bool)> = sqlx::query_as(
        "SELECT rolcanlogin, rolsuper, rolcreaterole FROM pg_roles WHERE rolname = $1",
    )
    .bind(&role)
    .fetch_all(test.admin())
    .await
    .unwrap();
    assert_eq!(
        attrs,
        vec![(false, false, false)],
        "NOLOGIN, no extra attributes"
    );
    let password: Option<String> =
        query_scalar("SELECT rolpassword FROM pg_authid WHERE rolname = $1")
            .bind(&role)
            .fetch_one(test.admin())
            .await
            .unwrap();
    assert_eq!(password, None);

    let member_of = |role: String| async {
        let mut roles: Vec<String> = query_scalar(
            "SELECT g.rolname::text FROM pg_auth_members m \
             JOIN pg_roles g ON g.oid = m.roleid JOIN pg_roles r ON r.oid = m.member \
             WHERE r.rolname = $1 AND m.set_option AND NOT m.inherit_option ORDER BY 1",
        )
        .bind(role)
        .fetch_all(test.admin())
        .await
        .unwrap();
        roles.sort();
        roles
    };
    assert_eq!(
        member_of(role.clone()).await,
        vec![
            fx.schema("a1").role().clone(),
            fx.schema("a2").role().clone()
        ]
    );
    assert_eq!(
        member_of(fx.role(&fx.plugin_b())).await,
        vec![fx.schema("b").role().clone()]
    );
    // It holds no role beyond those (inherit or not), and harness_app is not a member of it.
    let all: Vec<String> = scalar_strings(
        &test,
        &format!(
            "SELECT g.rolname::text FROM pg_auth_members m JOIN pg_roles g ON g.oid = m.roleid \
             JOIN pg_roles r ON r.oid = m.member WHERE r.rolname = '{role}'"
        ),
    )
    .await;
    assert_eq!(all.len(), 2, "{all:?}");
    let app_in_plugin: Vec<String> = scalar_strings(
        &test,
        &format!(
            "SELECT r.rolname::text FROM pg_auth_members m JOIN pg_roles g ON g.oid = m.roleid \
             JOIN pg_roles r ON r.oid = m.member WHERE g.rolname = '{role}'"
        ),
    )
    .await;
    assert!(
        app_in_plugin.iter().all(|r| r != "harness_app"),
        "{app_in_plugin:?}"
    );
    // A schema role of another plugin gets nothing from this one.
    let usage: bool = query_scalar("SELECT has_schema_privilege($1, $2, 'USAGE')")
        .bind(&role)
        .bind(fx.schema("b").name())
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert!(
        !usage,
        "no privilege on another plugin's schema without SET ROLE"
    );
}

#[tokio::test]
async fn a_plugin_pool_cannot_switch_to_another_plugins_schema_role() {
    let fx = Fx { tag: "x" };
    let test = TestDb::with_plan(&fx.plan()).await.unwrap();
    let (role_a, role_b) = (fx.role(&fx.plugin_a()), fx.role(&fx.plugin_b()));
    enable_login(&test, &role_a).await;
    enable_login(&test, &role_b).await;
    let cfg = config(&[
        (&fx.plugin_a(), url_as(&test, &role_a), 2),
        (&fx.plugin_b(), url_as(&test, &role_b), 2),
    ]);
    let db = connect(&test, &fx, &cfg).await.unwrap();
    let pool_a = db.for_schema(&fx.schema("a1"));
    let me: String = query_scalar("SELECT session_user::text")
        .fetch_one(pool_a)
        .await
        .unwrap();
    assert_eq!(me, role_a, "the plugin pool logs in as the plugin's role");

    let mut conn = pool_a.acquire().await.unwrap();
    for own in ["a1", "a2"] {
        raw_sql(AssertSqlSafe(format!(
            "SET ROLE \"{}\"; RESET ROLE",
            fx.schema(own).role()
        )))
        .execute(&mut *conn)
        .await
        .unwrap();
    }
    for other in [fx.schema("b").role(), "harness_app".to_owned()] {
        let err = raw_sql(AssertSqlSafe(format!("SET ROLE \"{other}\"")))
            .execute(&mut *conn)
            .await
            .unwrap_err();
        assert_eq!(
            err.as_database_error().unwrap().code().as_deref(),
            Some("42501"),
            "{other}"
        );
    }
    drop(conn);

    // Through Tx: each plugin's transactions go to its own pool and run as its schema role.
    let cx = user_ctx(manual_clock());
    for (suffix, expected) in [("a2", role_a.clone()), ("b", role_b.clone())] {
        let mut tx = Tx::begin(&db, fx.schema(suffix), &cx).await.unwrap();
        let (current, session): (String, String) =
            sqlx::query_as("SELECT current_user::text, session_user::text")
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        assert_eq!(current, fx.schema(suffix).role());
        assert_eq!(session, expected);
        let n: i64 = query_scalar(AssertSqlSafe(format!(
            "SELECT count(*) FROM fx_plr_x_{suffix}.item"
        )))
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        assert_eq!(n, 0);
        tx.rollback().await.unwrap();
    }
    // The shared Db has no pool of its own for a schema of a plugin without an entry.
    disable_login(&test, &role_a).await;
    disable_login(&test, &role_b).await;
}

#[tokio::test]
async fn the_default_config_builds_no_plugin_pool() {
    let fx = Fx { tag: "d" };
    let test = TestDb::with_plan(&fx.plan()).await.unwrap();
    let db = connect(&test, &fx, &config(&[])).await.unwrap();
    assert_eq!(db.plugin_pool_count(), 0);
    for suffix in ["a1", "a2", "b"] {
        let schema = fx.schema(suffix);
        assert!(!db.uses_plugin_pool(&schema));
        assert!(std::ptr::eq(db.for_schema(&schema), db.pool()));
    }
    // A transaction runs on the main pool, exactly as before.
    let cx = user_ctx(manual_clock());
    let mut tx = Tx::begin(&db, fx.schema("a1"), &cx).await.unwrap();
    let session: String = query_scalar("SELECT session_user::text")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_ne!(session, fx.role(&fx.plugin_a()));
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn a_configured_plugin_pool_serves_its_plugin_and_respects_max_connections() {
    let fx = Fx { tag: "m" };
    let test = TestDb::with_plan(&fx.plan()).await.unwrap();
    let role_a = fx.role(&fx.plugin_a());
    enable_login(&test, &role_a).await;
    let cfg = config(&[(&fx.plugin_a(), url_as(&test, &role_a), 1)]);
    let db = connect(&test, &fx, &cfg).await.unwrap();
    assert_eq!(db.plugin_pool_count(), 1);
    assert!(db.uses_plugin_pool(&fx.schema("a1")));
    assert!(db.uses_plugin_pool(&fx.schema("a2")));
    assert!(
        !db.uses_plugin_pool(&fx.schema("b")),
        "plugin b has no entry"
    );
    assert!(std::ptr::eq(db.for_schema(&fx.schema("b")), db.pool()));
    // The lookup handle keeps the plugin's own login; everything else uses the lookup pool.
    let lookup = Db::connect_lookup_with(test.connect_options(), &cfg, ProcessKind::Server)
        .await
        .unwrap()
        .with_plugin_pools_of(&db);
    let own = |db: &Db| std::ptr::from_ref(db.for_schema(&fx.schema("a1")));
    assert_eq!(own(&lookup), own(&db));
    assert!(std::ptr::eq(
        lookup.for_schema(&fx.schema("b")),
        lookup.pool()
    ));

    let cx = user_ctx(manual_clock());
    let first = Tx::begin(&db, fx.schema("a1"), &cx).await.unwrap();
    // The one connection of the plugin's pool is held; a second transaction of the same plugin
    // (even for its other schema) waits and times out. The main pool is not touched.
    let started = std::time::Instant::now();
    let err = Tx::begin(&db, fx.schema("a2"), &cx).await.unwrap_err();
    assert!(started.elapsed() >= Duration::from_millis(250));
    assert_eq!(err.error_code(), ErrorCode::ServiceUnavailable, "{err}");
    let other = Tx::begin(&db, fx.schema("b"), &cx).await.unwrap();
    other.rollback().await.unwrap();
    first.rollback().await.unwrap();
    // Released: it works again.
    Tx::begin(&db, fx.schema("a2"), &cx)
        .await
        .unwrap()
        .rollback()
        .await
        .unwrap();
    disable_login(&test, &role_a).await;
}

#[tokio::test]
async fn an_unknown_plugin_in_the_config_is_refused() {
    let fx = Fx { tag: "u" };
    let test = TestDb::with_plan(&fx.plan()).await.unwrap();
    let cfg = config(&[("no-such-plugin", Secret::new("postgres://x@h/x"), 2)]);
    let err = connect(&test, &fx, &cfg).await.unwrap_err();
    assert!(matches!(err, DbError::Config { .. }), "{err}");
    assert!(!format!("{err}").contains("postgres://"));
}

#[tokio::test]
async fn a_plugin_pool_url_must_log_in_as_the_plugins_role() {
    let fx = Fx { tag: "l" };
    let test = TestDb::with_plan(&fx.plan()).await.unwrap();
    let role_a = fx.role(&fx.plugin_a());
    // The shared application login, and another plugin's login, are refused for plugin a.
    for wrong in ["harness_app".to_owned(), fx.role(&fx.plugin_b())] {
        let cfg = config(&[(&fx.plugin_a(), url_as(&test, &wrong), 2)]);
        let err = connect(&test, &fx, &cfg).await.unwrap_err();
        assert!(matches!(err, DbError::Config { .. }), "{wrong}: {err}");
        assert!(!format!("{err}").contains("postgres://"));
        assert!(!format!("{err}").contains(PASSWORD));
    }
    // The plugin's own login is accepted without a connection (the pool is lazy: the role is
    // still NOLOGIN here).
    let cfg = config(&[(&fx.plugin_a(), url_as(&test, &role_a), 2)]);
    let db = connect(&test, &fx, &cfg).await.unwrap();
    assert_eq!(db.plugin_pool_count(), 1);
}

#[tokio::test]
async fn a_budget_over_the_limit_fails_the_connect() {
    let fx = Fx { tag: "b" };
    let test = TestDb::with_plan(&fx.plan()).await.unwrap();
    let url = url_as(&test, &fx.role(&fx.plugin_a()));
    // 30 + 4 + 2 + 8 + 10 = 54.
    let mut cfg = config(&[(&fx.plugin_a(), url, 10)]);
    cfg.connections_budget = Some(53);
    let err = connect(&test, &fx, &cfg).await.unwrap_err();
    assert!(matches!(err, DbError::ConnectionBudget { .. }), "{err}");
    cfg.connections_budget = Some(54);
    connect(&test, &fx, &cfg).await.unwrap();
}

#[tokio::test]
async fn a_fresh_database_migrates_with_a_nonempty_plugin_pool_config() {
    let fx = Fx { tag: "f" };
    let test = TestDb::empty().await.unwrap();
    // The roles may not be login roles, or even exist yet in a fresh cluster: pools are lazy.
    let cfg = config(&[(&fx.plugin_a(), url_as(&test, &fx.role(&fx.plugin_a())), 2)]);
    let db = connect(&test, &fx, &cfg).await.unwrap();
    assert_eq!(db.plugin_pool_count(), 1);
    let mut conn = test.connect_admin().await.unwrap();
    run_all(&mut conn, &fx.plan()).await.unwrap();
    let roles = scalar_strings(
        &test,
        "SELECT rolname::text FROM pg_roles WHERE rolname LIKE 'workplace_plugin_fxplr_f_%' ORDER BY 1",
    )
    .await;
    assert_eq!(roles.len(), 2, "{roles:?}");
    // A repeat run changes nothing and does not fail.
    run_all(&mut conn, &fx.plan()).await.unwrap();
}

#[tokio::test]
async fn the_startup_check_detects_a_missing_or_wrong_membership() {
    let fx = Fx { tag: "g" };
    let plan = fx.plan();
    let test = TestDb::with_plan(&plan).await.unwrap();
    let role_a = fx.role(&fx.plugin_a());
    // Pools are configured (lazy; never used here), so the check covers plugin a.
    let url = url_as(&test, &role_a);
    let cfg = config(&[(&fx.plugin_a(), url, 2)]);
    let db = connect(&test, &fx, &cfg).await.unwrap();
    check_versions(&db, &plan).await.unwrap();

    let problems = |err: VersionCheckError| match err {
        VersionCheckError::NotReady { problems } => problems,
        other @ VersionCheckError::Database(_) => panic!("{other:?}"),
    };
    let a2_role = fx.schema("a2").role();
    admin(&test, &format!("REVOKE \"{a2_role}\" FROM \"{role_a}\"")).await;
    let found = problems(check_versions(&db, &plan).await.unwrap_err());
    assert!(
        found.iter().any(|p| matches!(
            p,
            VersionProblem::PluginRoleNotGranted { plugin, schema_role, .. }
                if *plugin == fx.plugin_a() && *schema_role == a2_role
        )),
        "{found:?}"
    );
    let text = format!("{}", check_versions(&db, &plan).await.unwrap_err());
    assert!(text.contains(&role_a) && text.contains(&a2_role), "{text}");

    // Restore, then break the other way: a membership beyond the plugin's own schemas.
    admin(
        &test,
        &format!("GRANT \"{a2_role}\" TO \"{role_a}\" WITH INHERIT FALSE, SET TRUE"),
    )
    .await;
    check_versions(&db, &plan).await.unwrap();
    let b_role = fx.schema("b").role();
    admin(
        &test,
        &format!("GRANT \"{b_role}\" TO \"{role_a}\" WITH INHERIT FALSE, SET TRUE"),
    )
    .await;
    let found = problems(check_versions(&db, &plan).await.unwrap_err());
    assert!(
        found.iter().any(|p| matches!(
            p,
            VersionProblem::PluginRoleOverbroad { plugin, other, .. }
                if *plugin == fx.plugin_a() && *other == b_role
        )),
        "{found:?}"
    );
    admin(&test, &format!("REVOKE \"{b_role}\" FROM \"{role_a}\"")).await;
    // harness_app must not be a member of the plugin role.
    admin(
        &test,
        &format!("GRANT \"{role_a}\" TO harness_app WITH INHERIT FALSE, SET TRUE"),
    )
    .await;
    let found = problems(check_versions(&db, &plan).await.unwrap_err());
    assert!(
        found
            .iter()
            .any(|p| matches!(p, VersionProblem::PluginRoleOverbroad { other, .. } if other == "harness_app")),
        "{found:?}"
    );
    admin(&test, &format!("REVOKE \"{role_a}\" FROM harness_app")).await;
    check_versions(&db, &plan).await.unwrap();
}

#[tokio::test]
async fn the_check_ignores_plugins_without_a_pool_entry() {
    let fx = Fx { tag: "i" };
    let plan = fx.plan();
    let test = TestDb::with_plan(&plan).await.unwrap();
    let role_a = fx.role(&fx.plugin_a());
    let a2_role = fx.schema("a2").role();
    admin(&test, &format!("REVOKE \"{a2_role}\" FROM \"{role_a}\"")).await;
    let db = connect(&test, &fx, &config(&[])).await.unwrap();
    check_versions(&db, &plan).await.unwrap();
    admin(
        &test,
        &format!("GRANT \"{a2_role}\" TO \"{role_a}\" WITH INHERIT FALSE, SET TRUE"),
    )
    .await;
}

/// D1: a send needs two Mail-pool connections (the fence hold and the short claim transaction),
/// so `[db.plugin_pools.mail]` may not be smaller than two.
#[tokio::test]
async fn the_mail_plugin_pool_needs_at_least_two_connections() {
    let test = TestDb::new().await.unwrap();
    let order = MigrationOrder::from_toml(
        "[[migrator]]\nschema = \"fx_plr_mailmin\"\ncrate = \"wrapt-fixture-plr-mailmin\"\npath = \"p/m\"\nplugin = \"mail\"\n",
    )
    .unwrap();
    let url = Secret::new(format!(
        "postgres://{}:pw@127.0.0.1:1/unused",
        plugin_role("mail")
    ));
    let build = |max: u32| {
        let cfg = config(&[("mail", Secret::new(url.expose()), max)]);
        let options = test.connect_options();
        let order = &order;
        async move { Db::connect_with_order(options, &cfg, ProcessKind::Server, order).await }
    };
    let err = build(1).await.expect_err("one connection is refused");
    assert!(
        matches!(err, DbError::Config { reason } if reason.contains("at least 2")),
        "{err}"
    );
    let db = build(2).await.expect("two connections are accepted");
    assert_eq!(db.plugin_pool_count(), 1);
}
