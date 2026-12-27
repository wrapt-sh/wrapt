//! `TestDb::empty` against a real server (set `WRAPT_TEST_DATABASE_URL`).

// Test helpers outside #[test] functions also unwrap: a failing helper must fail the test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::{Duration, Instant};

use sqlx::{Connection, PgConnection, query_scalar};
use wrapt_testkit::{TestDb, TestEnv, TestKitError};

async fn exists(server: &mut PgConnection, name: &str) -> bool {
    query_scalar("SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)")
        .bind(name)
        .fetch_one(server)
        .await
        .unwrap()
}

async fn force_drop(server: &mut PgConnection, name: &str) {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"
    )))
    .execute(server)
    .await
    .unwrap();
}

#[tokio::test]
async fn empty_creates_a_named_database_and_drops_it_on_drop() {
    let db = TestDb::empty().await.unwrap();
    let name = db.name().to_owned();
    assert!(name.starts_with("t_"));
    assert_eq!(name.len(), 2 + 32);
    assert!(name[2..].bytes().all(|b| b.is_ascii_hexdigit()));
    // UUIDv7: version nibble is 7.
    assert_eq!(name.as_bytes()[2 + 12], b'7');

    let mut server = db.connect_server().await.unwrap();
    assert!(exists(&mut server, &name).await);

    // The admin pool works and runs as a superuser in the new database; it has no migrations.
    let n: i64 = query_scalar("SELECT count(*) FROM pg_namespace WHERE nspname NOT LIKE 'pg_%' AND nspname <> 'information_schema'")
        .fetch_one(db.admin())
        .await
        .unwrap();
    assert_eq!(n, 1, "only `public`");
    assert!(db.url_without_password().ends_with(&name));

    db.close().await.unwrap();
    assert!(!exists(&mut server, &name).await);
    server.close().await.unwrap();
}

#[tokio::test]
async fn a_database_dropped_while_panicking_is_kept() {
    let kept = std::thread::spawn(|| {
        // A current-thread runtime inside the spawned thread: the TestDb is dropped by unwinding.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let db = TestDb::empty().await.unwrap();
            let name = db.name().to_owned();
            std::panic::resume_unwind(Box::new(name.clone()));
            #[allow(unreachable_code)]
            drop(db);
        });
    })
    .join()
    .unwrap_err();
    let name = kept.downcast_ref::<String>().unwrap().clone();

    let control = TestDb::empty().await.unwrap();
    let mut server = control.connect_server().await.unwrap();
    assert!(exists(&mut server, &name).await, "kept after a panic");
    force_drop(&mut server, &name).await;
    server.close().await.unwrap();
}

#[tokio::test]
async fn keep_mode_keeps_the_database() {
    let env = TestEnv::from_process().with_var("WRAPT_TEST_KEEP_DB", "1");
    let db = TestDb::empty_in(&env).await.unwrap();
    let name = db.name().to_owned();
    drop(db);

    let control = TestDb::empty().await.unwrap();
    let mut server = control.connect_server().await.unwrap();
    assert!(exists(&mut server, &name).await, "kept in keep-mode");
    force_drop(&mut server, &name).await;
    assert!(!exists(&mut server, &name).await);
    server.close().await.unwrap();
}

#[tokio::test]
async fn dropping_in_keep_mode_still_closes_the_pools() {
    let env = TestEnv::from_process().with_var("WRAPT_TEST_KEEP_DB", "1");
    // `new_in`, not `empty_in`: the app pool runs as `harness_app`, which exists once a template
    // is built.
    let db = TestDb::new_in(&env).await.unwrap();
    let name = db.name().to_owned();
    use_both_pools(&db).await;
    let admin = db.admin().clone();
    let app = db.db().pool().clone();
    // Let sqlx's return tasks put the connections back, so they are idle in their pools.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(admin.size() > 0 && app.size() > 0, "idle connections exist");
    drop(db);
    // A kept database must not keep the sessions of pool clones the test still holds.
    assert!(admin.is_closed(), "dropping marks the admin pool closed");
    assert!(
        app.is_closed(),
        "dropping marks the application pool closed"
    );

    let control = TestDb::empty().await.unwrap();
    let mut server = control.connect_server().await.unwrap();
    assert!(exists(&mut server, &name).await, "kept in keep-mode");
    // The close is driven on this runtime; wait for it while both clones are still alive.
    let started = Instant::now();
    loop {
        let sessions: i64 =
            query_scalar("SELECT count(*) FROM pg_stat_activity WHERE datname = $1")
                .bind(&name)
                .fetch_one(&mut server)
                .await
                .unwrap();
        if sessions == 0 && admin.size() == 0 && app.size() == 0 {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "idle sessions stay open: {sessions} on the database, admin pool {}, app pool {}",
            admin.size(),
            app.size()
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    force_drop(&mut server, &name).await;
    server.close().await.unwrap();
}

#[tokio::test]
async fn without_a_server_the_error_names_the_setup_doc() {
    let err = TestDb::empty_in(&TestEnv::default()).await.unwrap_err();
    assert!(matches!(err, TestKitError::NoServer));
    assert!(err.to_string().contains("docs/dev-setup.md"));
}

#[tokio::test]
async fn dropping_marks_both_pools_closed_and_drops_the_database() {
    let db = TestDb::empty().await.unwrap();
    // Idle connections in the admin pool.
    let _: i32 = query_scalar("SELECT 1")
        .fetch_one(db.admin())
        .await
        .unwrap();
    // Clones share the pools, so they show what the drop did to them.
    let admin = db.admin().clone();
    let app = db.db().pool().clone();
    assert!(!admin.is_closed() && !app.is_closed());
    let name = db.name().to_owned();
    drop(db);
    assert!(admin.is_closed(), "dropping marks the admin pool closed");
    assert!(
        app.is_closed(),
        "dropping marks the application pool closed"
    );
    let control = TestDb::empty().await.unwrap();
    let mut server = control.connect_server().await.unwrap();
    assert!(!exists(&mut server, &name).await, "the database is gone");
    server.close().await.unwrap();
}

/// One query on each pool, awaited: the connections go back to their pools in sqlx's background
/// return tasks, which only run when the test's runtime gets a turn.
async fn use_both_pools(db: &TestDb) {
    let _: i32 = query_scalar("SELECT 1")
        .fetch_one(db.admin())
        .await
        .unwrap();
    let _: i32 = query_scalar("SELECT 1")
        .fetch_one(db.db().pool())
        .await
        .unwrap();
}

#[tokio::test]
async fn dropping_after_using_both_pools_takes_well_under_the_pool_close_wait() {
    // `new`, not `empty`: the app pool runs as `harness_app`, which exists once a template is built.
    let db = TestDb::new().await.unwrap();
    use_both_pools(&db).await;
    let name = db.name().to_owned();
    let started = Instant::now();
    drop(db);
    let took = started.elapsed();
    assert!(took < Duration::from_secs(1), "drop took {took:?}");

    let control = TestDb::empty().await.unwrap();
    let mut server = control.connect_server().await.unwrap();
    assert!(!exists(&mut server, &name).await, "the database is gone");
    server.close().await.unwrap();
}

#[tokio::test]
async fn close_waits_for_both_pools_and_drops_the_database() {
    // `new`, not `empty`: the app pool runs as `harness_app`, which exists once a template is built.
    let db = TestDb::new().await.unwrap();
    use_both_pools(&db).await;
    let name = db.name().to_owned();
    let admin = db.admin().clone();
    let app = db.db().pool().clone();
    let started = Instant::now();
    db.close().await.unwrap();
    let took = started.elapsed();
    assert!(took < Duration::from_secs(1), "close took {took:?}");
    assert!(admin.is_closed() && app.is_closed());
    assert_eq!(admin.size(), 0);
    assert_eq!(app.size(), 0);

    let control = TestDb::empty().await.unwrap();
    let mut server = control.connect_server().await.unwrap();
    assert!(!exists(&mut server, &name).await, "the database is gone");
    server.close().await.unwrap();
}

#[tokio::test]
async fn close_in_keep_mode_keeps_the_database() {
    let env = TestEnv::from_process().with_var("WRAPT_TEST_KEEP_DB", "1");
    // `new_in`, not `empty_in`: the app pool runs as `harness_app`, which exists once a template
    // is built.
    let db = TestDb::new_in(&env).await.unwrap();
    let name = db.name().to_owned();
    use_both_pools(&db).await;
    let admin = db.admin().clone();
    let app = db.db().pool().clone();
    db.close().await.unwrap();
    // A kept database must not keep the test's sessions open.
    for (label, pool) in [("admin", &admin), ("application", &app)] {
        assert!(pool.is_closed(), "the {label} pool is closed");
        assert_eq!(pool.size(), 0, "the {label} pool holds no connection");
    }

    let control = TestDb::empty().await.unwrap();
    let mut server = control.connect_server().await.unwrap();
    assert!(exists(&mut server, &name).await, "kept in keep-mode");
    force_drop(&mut server, &name).await;
    server.close().await.unwrap();
}

#[tokio::test]
async fn close_with_a_connection_still_held_force_drops_after_the_wait() {
    let db = TestDb::empty().await.unwrap();
    let name = db.name().to_owned();
    // A connection the test still holds through a cloned pool keeps `Pool::close` waiting.
    let held = db.admin().clone().acquire().await.unwrap();
    let started = Instant::now();
    db.close().await.unwrap();
    let took = started.elapsed();
    assert!(
        took >= Duration::from_millis(1500) && took < Duration::from_secs(8),
        "close took {took:?}"
    );
    drop(held);

    let control = TestDb::empty().await.unwrap();
    let mut server = control.connect_server().await.unwrap();
    assert!(!exists(&mut server, &name).await, "the database is gone");
    server.close().await.unwrap();
}

#[tokio::test]
async fn a_cancelled_close_leaves_cleanup_to_drop() {
    let db = TestDb::empty().await.unwrap();
    let name = db.name().to_owned();
    let held = db.admin().clone().acquire().await.unwrap();
    // `close` is still waiting for the held connection when the timeout drops its future, which
    // owns the `TestDb`; its `Drop` must then remove the database.
    let outcome = tokio::time::timeout(Duration::from_millis(200), db.close()).await;
    assert!(outcome.is_err(), "close should still have been waiting");
    drop(held);

    let control = TestDb::empty().await.unwrap();
    let mut server = control.connect_server().await.unwrap();
    assert!(!exists(&mut server, &name).await, "the database is gone");
    server.close().await.unwrap();
}

#[tokio::test]
async fn faults_raise_once_fires_once_and_its_counter_survives_the_rollback() {
    use wrapt_testkit::faults::{raise_once, raise_once_after};

    let db = TestDb::empty().await.unwrap();
    let pool = db.admin();
    sqlx::raw_sql("CREATE TABLE public.fault_t (id int); CREATE TABLE public.fault_u (id int)")
        .execute(pool)
        .await
        .unwrap();
    raise_once(pool, "public.fault_t", "40P01").await.unwrap();
    raise_once_after(pool, "public.fault_u", "40001", 2)
        .await
        .unwrap();

    // The first insert fails with the chosen SQLSTATE; its transaction is aborted.
    let mut tx = pool.begin().await.unwrap();
    let err = sqlx::query("INSERT INTO public.fault_t VALUES (1)")
        .execute(&mut *tx)
        .await
        .unwrap_err();
    let code = err
        .as_database_error()
        .and_then(sqlx::error::DatabaseError::code);
    assert_eq!(code.as_deref(), Some("40P01"));
    tx.rollback().await.unwrap();

    // The retry passes: the counter was not rolled back with the transaction.
    sqlx::query("INSERT INTO public.fault_t VALUES (1)")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO public.fault_t VALUES (2)")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE public.fault_t SET id = id")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM public.fault_t")
        .execute(pool)
        .await
        .unwrap();

    // The n-th row fails, the ones before it pass, and it never fires again.
    sqlx::query("INSERT INTO public.fault_u VALUES (1)")
        .execute(pool)
        .await
        .unwrap();
    let err = sqlx::query("INSERT INTO public.fault_u VALUES (2)")
        .execute(pool)
        .await
        .unwrap_err();
    assert_eq!(
        err.as_database_error()
            .and_then(sqlx::error::DatabaseError::code)
            .as_deref(),
        Some("40001")
    );
    sqlx::query("INSERT INTO public.fault_u VALUES (2)")
        .execute(pool)
        .await
        .unwrap();

    // A table that is not plain is refused.
    assert!(
        raise_once(pool, "public.fault_t; drop", "40P01")
            .await
            .is_err()
    );
    assert!(raise_once(pool, "public.fault_t", "4").await.is_err());
}
