//! The delegated scope `Tx::delegated` and the bootstrap's delegation memberships (ADR-0126,
//! sections 1 and 2). Needs `WRAPT_TEST_DATABASE_URL`.
//!
//! Roles are cluster-wide, so every test file section uses names of its own (a tag), and the
//! test that turns a plugin role into a login role puts it back to `NOLOGIN` at the end.

// Test helpers outside #[test] functions also unwrap: a failing helper must fail the test.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr
)]

use std::any::Any;
use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::pin;
use std::task::Poll;
use std::time::Duration;

use sqlx::{AssertSqlSafe, PgConnection, query, query_scalar, raw_sql};
use wrapt_config::Secret;
use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_db::migrate::{MigrationOrder, MigrationPlan, MigratorSpec, check_versions, run_all};
use wrapt_db::{
    Db, DbConfig, DbError, Delegation, PluginPoolConfig, ProcessKind, Schema, Tx, plugin_role,
};
use wrapt_testkit::{TestDb, manual_clock, user_ctx};

const PASSWORD: &str = "dlg-test-pw";

/// The fixture of one test: foundation schema `fx_fnd_<tag>` (plugin `fxfnd-<tag>`, which
/// `delegates` to `fxdep-<tag>` only), dependent schema `fx_dep_<tag>` (plugin `fxdep-<tag>`) and
/// another plugin's schema `fx_oth_<tag>` (plugin `fxoth-<tag>`, not allowed to delegate).
struct Fx {
    tag: &'static str,
    delegates: bool,
}

impl Fx {
    fn new(tag: &'static str) -> Self {
        Self {
            tag,
            delegates: true,
        }
    }
    fn schema(&self, kind: &str) -> Schema {
        Schema::parse(&format!("fx_{kind}_{}", self.tag)).unwrap()
    }
    fn fnd(&self) -> Schema {
        self.schema("fnd")
    }
    fn dep(&self) -> Schema {
        self.schema("dep")
    }
    fn oth(&self) -> Schema {
        self.schema("oth")
    }
    fn plugin(&self, kind: &str) -> String {
        format!("fx{kind}-{}", self.tag)
    }
    fn order(&self) -> MigrationOrder {
        let t = self.tag;
        let delegates = if self.delegates {
            format!("delegates = [\"fxdep-{t}\", \"fxghost-{t}\"]\n")
        } else {
            String::new()
        };
        MigrationOrder::from_toml(&format!(
            "[[migrator]]\nschema = \"fx_fnd_{t}\"\ncrate = \"wrapt-fixture-dlg-fnd-{t}\"\npath = \"p/f\"\nplugin = \"fxfnd-{t}\"\n{delegates}\
             [[migrator]]\nschema = \"fx_dep_{t}\"\ncrate = \"wrapt-fixture-dlg-dep-{t}\"\npath = \"p/d\"\nplugin = \"fxdep-{t}\"\n\
             [[migrator]]\nschema = \"fx_oth_{t}\"\ncrate = \"wrapt-fixture-dlg-oth-{t}\"\npath = \"p/o\"\nplugin = \"fxoth-{t}\"\n"
        ))
        .unwrap()
    }
    fn plan(&self) -> MigrationPlan {
        let t = self.tag;
        let spec = |kind: &str, table: &str| {
            let sql = format!(
                "SET lock_timeout = '5s';\nCREATE TABLE fx_{kind}_{t}.{table} (id int PRIMARY KEY, label text);\n-- dlg"
            );
            MigratorSpec::from_migrations(
                self.schema(kind),
                &format!("wrapt-fixture-dlg-{kind}-{t}"),
                &[(1, &sql)],
            )
        };
        MigrationPlan::new(
            &self.order(),
            [spec("fnd", "item"), spec("dep", "own"), spec("oth", "own")],
        )
        .unwrap()
    }
    /// The delegation the composition root would issue for the dependent.
    fn delegation(&self) -> Delegation {
        Delegation::issue(&self.plugin("dep"), [self.dep()], self.fnd())
    }
    async fn test_db(&self) -> TestDb {
        TestDb::with_plan(&self.plan()).await.unwrap()
    }
    fn fnd_table(&self) -> String {
        format!("fx_fnd_{}.item", self.tag)
    }
    fn dep_table(&self) -> String {
        format!("fx_dep_{}.own", self.tag)
    }
}

async fn begin(db: &Db, schema: Schema) -> Tx {
    Tx::begin(db, schema, &user_ctx(manual_clock()))
        .await
        .unwrap()
}

async fn current_user(conn: &mut PgConnection) -> String {
    query_scalar("SELECT current_user::text")
        .fetch_one(conn)
        .await
        .unwrap()
}

async fn insert(conn: &mut PgConnection, table: &str, id: i32) -> Result<(), DbError> {
    query(AssertSqlSafe(format!(
        "INSERT INTO {table} (id, label) VALUES ({id}, 'x')"
    )))
    .execute(conn)
    .await
    .map(|_| ())
    .map_err(DbError::from_sqlx)
}

async fn visible(test: &TestDb, table: &str) -> i64 {
    query_scalar(AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
        .fetch_one(test.admin())
        .await
        .unwrap()
}

fn assert_denied(result: Result<impl std::fmt::Debug, DbError>, what: &str) {
    match result {
        Err(DbError::PermissionDenied { .. }) => {}
        other => panic!("{what}: expected permission denied (42501), got {other:?}"),
    }
}

/// Polls `fut` and returns its panic instead of unwinding through the caller.
async fn catching<F: Future>(fut: F) -> Result<F::Output, Box<dyn Any + Send>> {
    let mut fut = pin!(fut);
    std::future::poll_fn(
        |cx| match catch_unwind(AssertUnwindSafe(|| fut.as_mut().poll(cx))) {
            Ok(Poll::Pending) => Poll::Pending,
            Ok(Poll::Ready(value)) => Poll::Ready(Ok(value)),
            Err(panic) => Poll::Ready(Err(panic)),
        },
    )
    .await
}

#[tokio::test]
async fn delegated_scope_runs_as_foundation_and_restores() {
    let fx = Fx::new("s");
    let test = fx.test_db().await;
    let mut tx = begin(test.db(), fx.dep()).await;
    assert_eq!(current_user(&mut tx).await, fx.dep().role());
    let (fnd, dep) = (fx.fnd(), fx.dep());
    let table = fx.fnd_table();
    let (user, schema, actor_kept) = tx
        .delegated(
            &fx.delegation(),
            async |tx: &mut Tx| -> Result<_, DbError> {
                let user = current_user(tx).await;
                insert(tx, &table, 1).await?;
                Ok((
                    user,
                    tx.schema().name().to_owned(),
                    tx.actor().is_some() && tx.correlation_id().is_some(),
                ))
            },
        )
        .await
        .unwrap();
    assert_eq!(user, fnd.role());
    assert_eq!(schema, fnd.name());
    assert!(
        actor_kept,
        "the actor and the correlation id stay the caller's"
    );
    assert_eq!(current_user(&mut tx).await, dep.role());
    assert_eq!(tx.schema(), &dep);
    assert!(tx.actor().is_some() && tx.correlation_id().is_some());
    insert(&mut tx, &fx.dep_table(), 1).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(visible(&test, &fx.fnd_table()).await, 1);
    assert_eq!(visible(&test, &fx.dep_table()).await, 1);
}

#[tokio::test]
async fn dependent_cannot_reach_foundation_tables_outside_scope() {
    let fx = Fx::new("s");
    let test = fx.test_db().await;
    let table = fx.fnd_table();
    // Before the scope: each refused statement aborts its transaction, so each gets its own.
    let mut tx = begin(test.db(), fx.dep()).await;
    let r = query(AssertSqlSafe(format!("SELECT * FROM {table}")))
        .fetch_all(&mut *tx)
        .await
        .map_err(DbError::from_sqlx);
    assert_denied(r, "select before");
    let mut tx = begin(test.db(), fx.dep()).await;
    assert_denied(insert(&mut tx, &table, 9).await, "insert before");
    // After the scope, in the same transaction that ran one.
    for (name, write) in [("select after", false), ("insert after", true)] {
        let mut tx = begin(test.db(), fx.dep()).await;
        tx.delegated(
            &fx.delegation(),
            async |tx: &mut Tx| -> Result<(), DbError> { insert(tx, &fx.fnd_table(), 2).await },
        )
        .await
        .unwrap();
        let r = if write {
            insert(&mut tx, &table, 3).await
        } else {
            query(AssertSqlSafe(format!("SELECT * FROM {table}")))
                .fetch_all(&mut *tx)
                .await
                .map(|_| ())
                .map_err(DbError::from_sqlx)
        };
        assert_denied(r, name);
    }
}

#[tokio::test]
async fn scope_restores_role_when_f_fails() {
    let fx = Fx::new("s");
    let test = fx.test_db().await;
    let mut tx = begin(test.db(), fx.dep()).await;
    let err = tx
        .delegated(
            &fx.delegation(),
            async |tx: &mut Tx| -> Result<(), DbError> {
                assert_eq!(tx.schema(), &fx.fnd());
                Err(DbError::NotFound)
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, DbError::NotFound), "{err:?}");
    assert_eq!(current_user(&mut tx).await, fx.dep().role());
    assert_eq!(tx.schema(), &fx.dep());
    insert(&mut tx, &fx.dep_table(), 1).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(visible(&test, &fx.dep_table()).await, 1);
}

#[tokio::test]
async fn scope_restores_role_on_panic() {
    let fx = Fx::new("s");
    let test = fx.test_db().await;
    let mut tx = begin(test.db(), fx.dep()).await;
    let outcome = catching(tx.delegated(
        &fx.delegation(),
        async |tx: &mut Tx| -> Result<(), DbError> {
            // After an await, so the panic comes from a later poll, not the first.
            let _ = current_user(tx).await;
            panic!("the scope's closure panics");
        },
    ))
    .await;
    let panic = outcome.expect_err("the panic must reach the caller");
    let text = panic.downcast_ref::<&str>().copied().unwrap_or_default();
    assert_eq!(text, "the scope's closure panics", "the original panic");
    assert_eq!(current_user(&mut tx).await, fx.dep().role());
    assert_eq!(tx.schema(), &fx.dep());
    insert(&mut tx, &fx.dep_table(), 1).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(visible(&test, &fx.dep_table()).await, 1);
}

#[tokio::test]
async fn failed_switch_back_aborts_tx() {
    let fx = Fx::new("s");
    let test = fx.test_db().await;
    let mut tx = begin(test.db(), fx.dep()).await;
    insert(&mut tx, &fx.dep_table(), 1).await.unwrap();
    let table = fx.fnd_table();
    let err = tx
        .delegated(
            &fx.delegation(),
            async |tx: &mut Tx| -> Result<(), DbError> {
                insert(tx, &table, 1).await?;
                // The error is swallowed, but the transaction is aborted: `SET LOCAL ROLE` fails.
                let _ = query("SELECT 1/0").fetch_one(&mut **tx).await;
                Ok(())
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&err, DbError::RoleSwitch { schema, .. } if schema == fx.dep().name()),
        "{err:?}"
    );
    assert_eq!(
        err.sqlstate(),
        Some("25P02"),
        "the statement that failed is reported"
    );
    // A poisoned transaction never runs another statement.
    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            let _conn: &PgConnection = &tx;
        }))
        .is_err()
    );
    let err = tx.commit().await.unwrap_err();
    assert_eq!(err.error_code(), ErrorCode::Internal);
    assert_eq!(visible(&test, &fx.fnd_table()).await, 0);
    assert_eq!(visible(&test, &fx.dep_table()).await, 0);
}

#[tokio::test]
async fn cancelled_scope_poisons_tx() {
    let fx = Fx::new("s");
    let test = fx.test_db().await;
    for mid_statement in [false, true] {
        let mut tx = begin(test.db(), fx.dep()).await;
        insert(&mut tx, &fx.dep_table(), 1).await.unwrap();
        let table = fx.fnd_table();
        let cancelled = tokio::time::timeout(
            Duration::from_millis(300),
            tx.delegated(
                &fx.delegation(),
                async |tx: &mut Tx| -> Result<(), DbError> {
                    insert(tx, &table, 1).await?;
                    if mid_statement {
                        let _ = query("SELECT pg_sleep(30)").execute(&mut **tx).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                    Ok(())
                },
            ),
        )
        .await;
        assert!(
            cancelled.is_err(),
            "the scope must be cancelled by the timeout"
        );
        // A poisoned transaction runs no statement in the foundation's role: using it panics.
        let used = catch_unwind(AssertUnwindSafe(|| {
            let _conn: &PgConnection = &tx;
        }));
        assert!(used.is_err(), "mid_statement = {mid_statement}");
        let used = catch_unwind(AssertUnwindSafe(|| {
            let _conn: &mut PgConnection = &mut tx;
        }));
        assert!(used.is_err(), "mid_statement = {mid_statement}");
        let err = tx.commit().await.unwrap_err();
        assert_eq!(err.error_code(), ErrorCode::Internal);
        assert_eq!(visible(&test, &fx.fnd_table()).await, 0);
        assert_eq!(visible(&test, &fx.dep_table()).await, 0);
    }
    // Dropping a poisoned transaction rolls it back too.
    let mut tx = begin(test.db(), fx.dep()).await;
    let _ = tokio::time::timeout(
        Duration::from_millis(100),
        tx.delegated(
            &fx.delegation(),
            async |tx: &mut Tx| -> Result<(), DbError> {
                insert(tx, &fx.fnd_table(), 5).await?;
                std::future::pending::<()>().await;
                Ok(())
            },
        ),
    )
    .await;
    drop(tx);
    assert_eq!(visible(&test, &fx.fnd_table()).await, 0);
}

#[tokio::test]
async fn nested_scope_refused() {
    let fx = Fx::new("s");
    let test = fx.test_db().await;
    let mut tx = begin(test.db(), fx.dep()).await;
    let d = fx.delegation();
    let inner = tx
        .delegated(&d, async |tx: &mut Tx| -> Result<DbError, DbError> {
            let refused = tx
                .delegated(&d, async |_tx: &mut Tx| -> Result<(), DbError> { Ok(()) })
                .await
                .unwrap_err();
            // The refusal changed nothing: still the foundation's role and schema.
            assert_eq!(current_user(tx).await, fx.fnd().role());
            assert_eq!(tx.schema(), &fx.fnd());
            Ok(refused)
        })
        .await
        .unwrap();
    assert!(matches!(inner, DbError::Delegation { .. }), "{inner:?}");
    assert_eq!(inner.error_code(), ErrorCode::Internal);
    assert_eq!(current_user(&mut tx).await, fx.dep().role());
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn delegation_for_another_caller_refused() {
    let fx = Fx::new("s");
    let test = fx.test_db().await;
    // A transaction of another plugin's schema, with the dependent's delegation.
    let mut tx = begin(test.db(), fx.oth()).await;
    let ran = std::cell::Cell::new(false);
    let err = tx
        .delegated(
            &fx.delegation(),
            async |_tx: &mut Tx| -> Result<(), DbError> {
                ran.set(true);
                Ok(())
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, DbError::Delegation { .. }), "{err:?}");
    assert!(!ran.get(), "f must not run");
    // Nothing happened to the transaction: role and schema are the caller's, and it commits.
    assert_eq!(current_user(&mut tx).await, fx.oth().role());
    assert_eq!(tx.schema(), &fx.oth());
    tx.commit().await.unwrap();
    // The reverse: the dependent's transaction with a delegation issued for another caller.
    let for_other = Delegation::issue(&fx.plugin("oth"), [fx.oth()], fx.fnd());
    let mut tx = begin(test.db(), fx.dep()).await;
    let err = tx
        .delegated(&for_other, async |_tx: &mut Tx| -> Result<(), DbError> {
            Ok(())
        })
        .await
        .unwrap_err();
    assert!(matches!(err, DbError::Delegation { .. }), "{err:?}");
    assert_eq!(current_user(&mut tx).await, fx.dep().role());
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn delegated_future_is_send() {
    let fx = Fx::new("s");
    let test = fx.test_db().await;
    let db = test.db().clone();
    let (dep, delegation, table) = (fx.dep(), fx.delegation(), fx.fnd_table());
    let user = tokio::spawn(async move {
        let mut tx = Tx::begin(&db, dep, &user_ctx(manual_clock())).await?;
        let user = tx
            .delegated(
                &delegation,
                async |tx: &mut Tx| -> Result<String, DbError> {
                    insert(tx, &table, 7).await?;
                    Ok(current_user(tx).await)
                },
            )
            .await?;
        tx.commit().await?;
        Ok::<_, DbError>(user)
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(user, fx.fnd().role());
    assert_eq!(visible(&test, &fx.fnd_table()).await, 1);
}

async fn admin(test: &TestDb, sql: &str) {
    raw_sql(AssertSqlSafe(sql.to_owned()))
        .execute(test.admin())
        .await
        .unwrap();
}

fn url_as(test: &TestDb, role: &str) -> Secret {
    let url = test.url_with_password();
    let (scheme, rest) = url.split_once("://").unwrap();
    let (_, host) = rest.rsplit_once('@').unwrap();
    Secret::new(format!("{scheme}://{role}:{PASSWORD}@{host}"))
}

#[tokio::test]
async fn plugin_login_role_can_delegate() {
    let fx = Fx::new("l");
    let test = fx.test_db().await;
    let (role_dep, role_oth) = (
        plugin_role(&fx.plugin("dep")),
        plugin_role(&fx.plugin("oth")),
    );
    for role in [&role_dep, &role_oth] {
        admin(
            &test,
            &format!("ALTER ROLE \"{role}\" LOGIN PASSWORD '{PASSWORD}'"),
        )
        .await;
    }
    let mut cfg = DbConfig::new(Secret::new("unused"));
    cfg.acquire_timeout_ms = 5000;
    for (plugin, role) in [(fx.plugin("dep"), &role_dep), (fx.plugin("oth"), &role_oth)] {
        cfg.plugin_pools.insert(
            plugin,
            PluginPoolConfig {
                url: url_as(&test, role),
                max_connections: 2,
            },
        );
    }
    let db = Db::connect_with_order(
        test.connect_options(),
        &cfg,
        ProcessKind::Server,
        &fx.order(),
    )
    .await
    .unwrap();

    // The start-up check accepts the delegation memberships (they are neither missing nor
    // overbroad), for the dependent's pool and the other plugin's pool alike.
    check_versions(&db, &fx.plan()).await.unwrap();

    // The dependent's login role has the bootstrap's membership: it switches into the foundation.
    let mut tx = begin(&db, fx.dep()).await;
    let session: String = query_scalar("SELECT session_user::text")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(
        session, role_dep,
        "the dependent's transaction uses its own login"
    );
    let table = fx.fnd_table();
    let user = tx
        .delegated(
            &fx.delegation(),
            async |tx: &mut Tx| -> Result<String, DbError> {
                insert(tx, &table, 1).await?;
                Ok(current_user(tx).await)
            },
        )
        .await
        .unwrap();
    assert_eq!(user, fx.fnd().role());
    tx.commit().await.unwrap();
    assert_eq!(visible(&test, &fx.fnd_table()).await, 1);

    // A plugin that is not in `delegates` has no membership: the switch fails.
    let for_other = Delegation::issue(&fx.plugin("oth"), [fx.oth()], fx.fnd());
    let mut tx = begin(&db, fx.oth()).await;
    let ran = std::cell::Cell::new(false);
    let err = tx
        .delegated(&for_other, async |_tx: &mut Tx| -> Result<(), DbError> {
            ran.set(true);
            Ok(())
        })
        .await
        .unwrap_err();
    assert!(
        matches!(&err, DbError::RoleSwitch { schema, .. } if schema == fx.fnd().name()),
        "{err:?}"
    );
    assert!(!ran.get(), "f must not run when the switch fails");
    // The failed switch aborted the transaction: it must not commit as if nothing happened.
    assert!(tx.commit().await.is_err());

    for role in [&role_dep, &role_oth] {
        admin(
            &test,
            &format!("ALTER ROLE \"{role}\" NOLOGIN PASSWORD NULL"),
        )
        .await;
    }
}

async fn memberships(test: &TestDb, member: &str, of: &str) -> Vec<(bool, bool)> {
    sqlx::query_as(
        "SELECT m.set_option, m.inherit_option FROM pg_auth_members m \
         JOIN pg_roles g ON g.oid = m.roleid JOIN pg_roles r ON r.oid = m.member \
         WHERE r.rolname = $1 AND g.rolname = $2",
    )
    .bind(member)
    .bind(of)
    .fetch_all(test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn bootstrap_grants_delegation_membership() {
    let fx = Fx::new("b");
    let plan = fx.plan();
    assert_eq!(plan.delegates_of(&fx.fnd()), ["fxdep-b", "fxghost-b"]);
    assert!(plan.delegates_of(&fx.dep()).is_empty());
    let without = Fx {
        tag: "b",
        delegates: false,
    }
    .plan();
    assert!(without.delegates_of(&fx.fnd()).is_empty());
    assert_ne!(
        plan.hash(),
        without.hash(),
        "delegates are part of the plan hash"
    );

    let test = TestDb::empty().await.unwrap();
    let mut conn = test.connect_admin().await.unwrap();
    run_all(&mut conn, &plan).await.unwrap();
    let foundation = fx.fnd().role();
    for plugin in ["fxdep-b", "fxghost-b"] {
        // The login role exists (NOLOGIN) even for a plugin that owns no schema in this plan.
        let (login, super_user): (bool, bool) =
            sqlx::query_as("SELECT rolcanlogin, rolsuper FROM pg_roles WHERE rolname = $1")
                .bind(plugin_role(plugin))
                .fetch_one(test.admin())
                .await
                .unwrap();
        assert!(!login && !super_user, "{plugin}");
        assert_eq!(
            memberships(&test, &plugin_role(plugin), &foundation).await,
            vec![(true, false)],
            "{plugin}: SET TRUE, INHERIT FALSE"
        );
    }
    // A plugin that is not listed has no membership of the foundation's role, nor does the app.
    assert!(
        memberships(&test, &plugin_role("fxoth-b"), &foundation)
            .await
            .is_empty()
    );
    // The foundation's own plugin keeps its own-schema membership and nothing is granted on the
    // foundation's tables to any role but its own.
    for role in [fx.dep().role(), fx.oth().role(), plugin_role("fxdep-b")] {
        let can: bool = query_scalar("SELECT has_table_privilege($1, $2, 'SELECT')")
            .bind(&role)
            .bind(fx.fnd_table())
            .fetch_one(test.admin())
            .await
            .unwrap();
        assert!(!can, "{role}");
    }
    // A second run changes nothing.
    let before: Vec<String> = query_scalar(
        "SELECT r.rolname::text || '>' || g.rolname::text || m.set_option::text || m.inherit_option::text \
         FROM pg_auth_members m JOIN pg_roles g ON g.oid = m.roleid \
         JOIN pg_roles r ON r.oid = m.member WHERE g.rolname LIKE 'harness_fx_%_b' OR r.rolname LIKE 'workplace_plugin_fx%_b' ORDER BY 1",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    let mut conn2 = test.connect_admin().await.unwrap();
    let report = run_all(&mut conn2, &plan).await.unwrap();
    assert!(report.migrators.iter().all(|m| m.applied.is_empty()));
    let after: Vec<String> = query_scalar(
        "SELECT r.rolname::text || '>' || g.rolname::text || m.set_option::text || m.inherit_option::text \
         FROM pg_auth_members m JOIN pg_roles g ON g.oid = m.roleid \
         JOIN pg_roles r ON r.oid = m.member WHERE g.rolname LIKE 'harness_fx_%_b' OR r.rolname LIKE 'workplace_plugin_fx%_b' ORDER BY 1",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    assert_eq!(before, after);
}
