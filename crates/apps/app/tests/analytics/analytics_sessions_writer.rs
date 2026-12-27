//! The sessions writer lease (plan `db-external-calls-rest` D2, tests S1 to S6): a session writer
//! holds no Postgres transaction and no pooled connection while it rewrites a property in
//! ClickHouse, a lease row says who writes, renewals keep it live, a lease that is lost stops the
//! writer before its next statement, and the row is released only after the writer's queries
//! ended. The compat lock keeps older releases (session-level advisory lock) and newer writers
//! out of each other's way.
//!
//! Needs `WRAPT_TEST_DATABASE_URL`, `WRAPT_TEST_CLICKHOUSE_*` and `WRAPT_TEST_S3_*` (each test
//! skips without them and fails under `CI`). Fictional data only.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::support;

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use support::analytics_world::{World, world_in_memory};
use tokio::sync::Notify;
use uuid::Uuid;
use wrapt_analytics::{
    AnalyticsPluginPurge, LOCK_NAMESPACE, LeaseTiming, session_rebuilder, with_property_lock,
    with_property_lock_for, with_property_lock_hooked, with_property_lock_with,
};
use wrapt_analytics_api::{AnalyticsError, SessionRules, SessionRulesSource, WRITER_LOCK_BUSY};
use wrapt_clickhouse::ClickHouse;
use wrapt_core::Ctx;
use wrapt_db::Db;
use wrapt_plugins_api::{PluginPurge, PurgeCtx};

const BOUND: Duration = Duration::from_secs(30);

async fn bounded<F: Future>(what: &str, f: F) -> F::Output {
    match tokio::time::timeout(BOUND, f).await {
        Ok(out) => out,
        Err(_) => panic!("{what} did not finish within 30 s"),
    }
}

struct Fx {
    w: World,
    cx: Ctx,
    property: u16,
}

struct DefaultRules;

#[async_trait]
impl SessionRulesSource for DefaultRules {
    async fn session_rules(&self, _property_id: u16) -> Result<SessionRules, AnalyticsError> {
        Ok(SessionRules::default())
    }
}

impl Fx {
    async fn new(name: &str) -> Option<Self> {
        let w = world_in_memory(name).await?;
        let cx = Ctx::system("sessions-writer-test", w.t.clock.clone());
        let id: i16 = sqlx::query_scalar(
            "INSERT INTO analytics.property (slug, name, kind, namespace, timezone, created_at, updated_at, project_id)
             VALUES ('acme-web', 'Acme web', 'web', 'acme.example', 'UTC', now(), now(), '01930000-0000-7000-8000-00000000de01') RETURNING id",
        )
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
        sqlx::query("INSERT INTO analytics.purge_fence (id) VALUES (true) ON CONFLICT DO NOTHING")
            .execute(w.t.test.admin())
            .await
            .unwrap();
        Some(Self {
            w,
            cx,
            property: u16::try_from(id).unwrap(),
        })
    }

    fn pg(&self) -> &sqlx::PgPool {
        self.w.t.test.admin()
    }

    fn db(&self) -> Db {
        self.w.t.app.platform.db.clone()
    }

    fn ch(&self) -> ClickHouse {
        self.w.handle.clone()
    }

    fn pid(&self) -> i32 {
        i32::from(self.property)
    }

    /// `(holder, live)` of the property's lease row.
    async fn row(&self) -> Option<(Uuid, bool)> {
        sqlx::query_as(
            "SELECT holder, lease_until > clock_timestamp() FROM analytics.session_writer
              WHERE property_id = $1",
        )
        .bind(self.pid())
        .fetch_optional(self.pg())
        .await
        .unwrap()
    }

    async fn rows(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM analytics.session_writer")
            .fetch_one(self.pg())
            .await
            .unwrap()
    }

    async fn insert_row(&self, holder: Uuid, lease_seconds: i64) {
        sqlx::query(
            "INSERT INTO analytics.session_writer (property_id, holder, claimed_at, lease_until)
             VALUES ($1, $2, clock_timestamp(), clock_timestamp() + $3 * interval '1 second')",
        )
        .bind(self.pid())
        .bind(holder)
        .bind(lease_seconds)
        .execute(self.pg())
        .await
        .unwrap();
    }

    async fn expire(&self) {
        sqlx::query(
            "UPDATE analytics.session_writer SET lease_until = clock_timestamp() - interval '1 second'",
        )
        .execute(self.pg())
        .await
        .unwrap();
    }

    async fn lease_epoch_micros(&self) -> i64 {
        sqlx::query_scalar(
            "SELECT (extract(epoch FROM lease_until) * 1000000)::bigint
               FROM analytics.session_writer WHERE property_id = $1",
        )
        .bind(self.pid())
        .fetch_one(self.pg())
        .await
        .unwrap()
    }

    /// Waits (bounded) until `check` holds.
    async fn until<F, Fut>(&self, what: &str, mut check: F)
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = bool>,
    {
        for _ in 0..200 {
            if check().await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("{what} did not happen within 10 s");
    }

    async fn running(&self, prefix: &str) -> u64 {
        self.w
            .handle
            .client()
            .query_raw(&format!(
                "SELECT count() FROM system.processes WHERE startsWith(query_id, '{prefix}')"
            ))
            .fetch_one::<u64>()
            .await
            .unwrap()
    }

    /// Starts a `sleep(3)` on `ch` (a tagged handle) and returns when ClickHouse runs it.
    async fn stray(
        &self,
        ch: ClickHouse,
        prefix: &str,
    ) -> tokio::task::JoinHandle<Result<(), wrapt_clickhouse::ClickHouseError>> {
        let task = tokio::spawn(async move { ch.execute("SELECT sleep(3) FORMAT Null").await });
        self.until("the stray query running", || async {
            self.running(prefix).await > 0
        })
        .await;
        task
    }

    /// Whether a fresh session (an older release's writer) can take the compat lock.
    async fn advisory_free(&self) -> bool {
        let mut conn = self.pg().acquire().await.unwrap();
        let got: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtext($1), $2)")
            .bind(LOCK_NAMESPACE)
            .bind(self.pid())
            .fetch_one(&mut *conn)
            .await
            .unwrap();
        if got {
            sqlx::query("SELECT pg_advisory_unlock(hashtext($1), $2)")
                .bind(LOCK_NAMESPACE)
                .bind(self.pid())
                .execute(&mut *conn)
                .await
                .unwrap();
        }
        got
    }

    async fn idle_in_transaction(&self) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity
              WHERE datname = current_database() AND pid <> pg_backend_pid()
                AND state LIKE 'idle in transaction%'",
        )
        .fetch_one(self.pg())
        .await
        .unwrap()
    }

    async fn cleanup(&self) {
        self.w.cleanup().await;
    }
}

fn prefix(holder: Uuid) -> String {
    format!("analytics-sessions-{}-", holder.hyphenated())
}

fn checked_out(db: &Db) -> i64 {
    i64::from(db.pool().size()) - i64::try_from(db.pool().num_idle()).unwrap()
}

macro_rules! fx {
    ($name:literal) => {
        match Fx::new($name).await {
            Some(fx) => fx,
            None => return,
        }
    };
}

const SHORT: LeaseTiming = LeaseTiming {
    lease: Duration::from_secs(2),
    renew_every: Duration::from_millis(500),
    grace: Duration::from_millis(500),
    settle_every: Duration::from_millis(200),
    settle_bound: Duration::from_secs(20),
};

// -- S1 ---------------------------------------------------------------------------------------

#[tokio::test]
async fn s1_no_transaction_and_no_request_pool_connection_is_held_while_the_writer_runs() {
    let fx = fx!("sw_s1");
    let db = fx.db();
    let baseline = checked_out(&db);
    let seen = with_property_lock(&db, &fx.ch(), fx.property, |writer| {
        let fx = &fx;
        let db = &db;
        async move {
            // The writer's handle works.
            writer.execute("SELECT 1 FORMAT Null").await.unwrap();
            // sqlx hands a finished connection back to the pool from a task of its own, so the
            // claim transaction's connection may still count for a moment: wait (bounded) until
            // it is back. A writer that holds a connection keeps the count above the baseline.
            let mut held = checked_out(db) - baseline;
            for _ in 0..40 {
                if held == 0 {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                held = checked_out(db) - baseline;
            }
            Ok::<_, AnalyticsError>((held, fx.idle_in_transaction().await, fx.row().await))
        }
    })
    .await
    .unwrap();
    assert_eq!(seen.0, 0, "no request pool connection is held");
    assert_eq!(seen.1, 0, "no backend idles in a transaction");
    assert!(
        matches!(seen.2, Some((_, true))),
        "the lease row is live: {:?}",
        seen.2
    );
    assert_eq!(fx.rows().await, 0, "the row is deleted after success");
    assert!(fx.advisory_free().await, "the compat lock is released");
    fx.cleanup().await;
}

// -- S2 ---------------------------------------------------------------------------------------

#[tokio::test]
async fn s2_a_live_row_makes_a_writer_answer_busy() {
    let fx = fx!("sw_s2a");
    let other = Uuid::now_v7();
    fx.insert_row(other, 120).await;
    let ran = AtomicBool::new(false);
    let busy = with_property_lock_for(
        &fx.db(),
        &fx.ch(),
        fx.property,
        Duration::from_secs(2),
        |_| async {
            ran.store(true, Ordering::SeqCst);
            Ok::<_, AnalyticsError>(())
        },
    )
    .await;
    assert_eq!(
        busy,
        Err(AnalyticsError::Conflict(WRITER_LOCK_BUSY.to_owned()))
    );
    assert!(!ran.load(Ordering::SeqCst), "the writer did not run");
    assert_eq!(
        fx.row().await.map(|r| r.0),
        Some(other),
        "the row is untouched"
    );
    assert!(
        fx.advisory_free().await,
        "a busy writer keeps no compat lock"
    );
    fx.cleanup().await;
}

#[tokio::test]
async fn s2_an_expired_row_of_a_crashed_holder_is_settled_and_taken_over() {
    let fx = fx!("sw_s2b");
    let old = Uuid::now_v7();
    fx.insert_row(old, 120).await;
    let stray = fx
        .stray(
            fx.ch().tagged(&format!("{}stray-", prefix(old))),
            &prefix(old),
        )
        .await;
    fx.expire().await;
    let holder = bounded(
        "the takeover",
        with_property_lock_for(
            &fx.db(),
            &fx.ch(),
            fx.property,
            Duration::from_secs(20),
            |_| async {
                let row = fx.row().await;
                Ok::<_, AnalyticsError>(row)
            },
        ),
    )
    .await
    .unwrap();
    let (holder, live) = holder.expect("the new writer holds a row");
    assert_ne!(holder, old, "the old row was replaced");
    assert!(live);
    let ended = bounded("the stray query", stray).await.unwrap();
    assert!(
        ended.is_err(),
        "the old holder's query was killed: {ended:?}"
    );
    assert_eq!(fx.rows().await, 0);
    fx.cleanup().await;
}

// -- S3 ---------------------------------------------------------------------------------------

#[tokio::test]
async fn s3_renewal_keeps_a_lease_live_past_its_length() {
    let fx = fx!("sw_s3a");
    let claimed = tokio::time::Instant::now();
    let first = std::sync::Mutex::new(None);
    let out = with_property_lock_with(
        &fx.db(),
        &fx.ch(),
        fx.property,
        Duration::from_secs(5),
        SHORT,
        |_| async {
            *first.lock().unwrap() = Some(fx.lease_epoch_micros().await);
            tokio::time::sleep(Duration::from_secs(5)).await;
            let live = fx.row().await;
            let last = fx.lease_epoch_micros().await;
            Ok::<_, AnalyticsError>((live, last))
        },
        std::future::ready(()),
    )
    .await
    .unwrap();
    assert!(claimed.elapsed() >= Duration::from_secs(5));
    assert!(
        matches!(out.0, Some((_, true))),
        "live past 2 s: {:?}",
        out.0
    );
    assert!(
        out.1 > first.lock().unwrap().unwrap() + 2_000_000,
        "the lease was extended by renewals"
    );
    assert_eq!(fx.rows().await, 0);
    fx.cleanup().await;
}

struct Dropped(Arc<AtomicBool>);

impl Drop for Dropped {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn s3_a_refused_renewal_stops_the_writer_before_its_next_statement() {
    let fx = fx!("sw_s3b");
    let dropped = Arc::new(AtomicBool::new(false));
    let statements = Arc::new(AtomicU32::new(0));
    let (ch, db, property) = (fx.ch(), fx.db(), fx.property);
    let (d2, s2) = (dropped.clone(), statements.clone());
    let writer = tokio::spawn(async move {
        with_property_lock_with(
            &db,
            &ch,
            property,
            Duration::from_secs(5),
            SHORT,
            |w| async move {
                let _mark = Dropped(d2);
                // Up to 5 s of statements, 100 ms apart.
                for _ in 0..50 {
                    w.execute("SELECT 1 FORMAT Null").await.unwrap();
                    s2.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                Ok::<_, AnalyticsError>(())
            },
            std::future::ready(()),
        )
        .await
    });
    fx.until("the writer's lease row", || async {
        fx.row().await.is_some()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(700)).await;
    let (holder, _) = fx.row().await.unwrap();
    // A recovery under the writer: another holder owns the row now, so every renewal is refused.
    let ended: i64 = sqlx::query_scalar(
        "UPDATE analytics.session_writer SET holder = $1 WHERE property_id = $2
         RETURNING (extract(epoch FROM lease_until) * 1000000)::bigint",
    )
    .bind(Uuid::now_v7())
    .bind(fx.pid())
    .fetch_one(fx.pg())
    .await
    .unwrap();
    let result = bounded("the writer", writer).await.unwrap();
    assert_eq!(
        result,
        Err(AnalyticsError::Internal),
        "a lost lease fails the call"
    );
    assert!(dropped.load(Ordering::SeqCst), "the work was dropped");
    assert!(
        statements.load(Ordering::SeqCst) < 30,
        "the writer stopped early: {} statements",
        statements.load(Ordering::SeqCst)
    );
    // No statement of the old holder started after the lease ended.
    fx.w.handle.execute("SYSTEM FLUSH LOGS").await.unwrap();
    let p = prefix(holder);
    let after =
        fx.w.handle
            .client()
            .query_raw(&format!(
                "SELECT count() FROM system.query_log
              WHERE startsWith(query_id, '{p}') AND type = 'QueryStart'
                AND query_start_time_microseconds > fromUnixTimestamp64Micro({ended})
                AND NOT startsWith(query, 'KILL') AND NOT startsWith(query, 'SYSTEM')"
            ))
            .fetch_one::<u64>()
            .await
            .unwrap();
    let all = fx
        .w
        .handle
        .client()
        .query_raw(&format!(
            "SELECT count() FROM system.query_log WHERE startsWith(query_id, '{p}') AND type = 'QueryStart'"
        ))
        .fetch_one::<u64>()
        .await
        .unwrap();
    assert!(all > 0, "the writer's statements carry its prefix");
    assert_eq!(after, 0, "no statement started after the lease ended");
    fx.cleanup().await;
}

#[tokio::test]
async fn s3_an_expired_lease_is_final() {
    let fx = fx!("sw_s3c");
    let revived: Arc<std::sync::Mutex<Option<bool>>> = Arc::new(std::sync::Mutex::new(None));
    let reached = Arc::new(Notify::new());
    let (ch, db, property) = (fx.ch(), fx.db(), fx.property);
    let (r2, n2) = (revived.clone(), reached.clone());
    let pg = fx.pg().clone();
    let writer = tokio::spawn(async move {
        with_property_lock_with(
            &db,
            &ch,
            property,
            Duration::from_secs(5),
            SHORT,
            |_| async {
                tokio::time::sleep(Duration::from_secs(5)).await;
                Ok::<_, AnalyticsError>(())
            },
            async move {
                // Reached after the writer lost its lease: renewals must not revive the row.
                tokio::time::sleep(Duration::from_millis(1300)).await;
                let live: Option<bool> = sqlx::query_scalar(
                    "SELECT lease_until > clock_timestamp() FROM analytics.session_writer",
                )
                .fetch_optional(&pg)
                .await
                .unwrap();
                *r2.lock().unwrap() = Some(live.unwrap_or(false));
                n2.notify_one();
            },
        )
        .await
    });
    fx.until("the writer's lease row", || async {
        fx.row().await.is_some()
    })
    .await;
    fx.expire().await;
    let result = bounded("the writer", writer).await.unwrap();
    assert_eq!(result, Err(AnalyticsError::Internal));
    assert_eq!(
        *revived.lock().unwrap(),
        Some(false),
        "an expired lease is never extended again"
    );
    // The lost writer is settled by a spawned task after the call returned.
    fx.until("the holder releasing what it still held", || async {
        fx.rows().await == 0
    })
    .await;
    fx.cleanup().await;
}

// -- S4 ---------------------------------------------------------------------------------------

#[tokio::test]
async fn s4_a_writer_that_failed_with_a_query_still_running_keeps_its_row_and_the_compat_lock() {
    let fx = fx!("sw_s4a");
    let stray: Arc<std::sync::Mutex<Option<tokio::task::JoinHandle<_>>>> =
        Arc::new(std::sync::Mutex::new(None));
    let (db, ch) = (fx.db(), fx.ch());
    let writer = with_property_lock_with(
        &db,
        &ch,
        fx.property,
        Duration::from_secs(20),
        SHORT,
        |writer| {
            let fx = &fx;
            let stray = stray.clone();
            async move {
                let (holder, _) = fx.row().await.unwrap();
                let task = fx.stray(writer, &prefix(holder)).await;
                *stray.lock().unwrap() = Some(task);
                Err::<(), _>(AnalyticsError::Internal)
            }
        },
        std::future::ready(()),
    );
    // While a query of the writer runs, its row stays and an older release's writer (the
    // compat lock) is refused; once it has ended and been settled both are released.
    let watcher = async {
        fx.until("the writer's lease row", || async {
            fx.row().await.is_some()
        })
        .await;
        let (holder, _) = fx.row().await.unwrap();
        let mut refused = false;
        for _ in 0..400 {
            if fx.running(&prefix(holder)).await > 0 {
                assert!(fx.row().await.is_some(), "the row stays while a query runs");
                assert!(
                    !fx.advisory_free().await,
                    "an older writer must be refused while a query of the writer runs"
                );
                refused = true;
            } else if refused {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the stray query was never seen running after the writer failed");
    };
    let both = Box::pin(async { tokio::join!(writer, watcher) });
    let (failed, ()) = bounded("the writer", both).await;
    assert_eq!(failed, Err(AnalyticsError::Internal));
    // The cleanup runs in a spawned task and ends after its next look at the queries.
    fx.until("the settled writer's row gone", || async {
        fx.rows().await == 0
    })
    .await;
    fx.until("the compat lock released after the settlement", || async {
        fx.advisory_free().await
    })
    .await;
    let task = stray.lock().unwrap().take().unwrap();
    let _ = bounded("the stray query", task).await;
    fx.cleanup().await;
}

#[tokio::test]
async fn s4_a_dropped_writer_future_is_settled_and_released_by_a_spawned_task() {
    let fx = fx!("sw_s4b");
    let (ch, db, property) = (fx.ch(), fx.db(), fx.property);
    let task = tokio::spawn(async move {
        with_property_lock(&db, &ch, property, |_| async {
            std::future::pending::<Result<(), AnalyticsError>>().await
        })
        .await
    });
    fx.until("the writer's lease row", || async {
        fx.row().await.is_some()
    })
    .await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    fx.until("the spawned release deleting the row", || async {
        fx.rows().await == 0
    })
    .await;
    fx.until("the compat lock released", || async {
        fx.advisory_free().await
    })
    .await;
    fx.cleanup().await;
}

#[tokio::test]
async fn s4_a_writer_cancelled_before_the_release_does_not_leak_the_lease() {
    let fx = fx!("sw_s4c");
    let reached = Arc::new(Notify::new());
    let (ch, db, property, r2) = (fx.ch(), fx.db(), fx.property, reached.clone());
    let task = tokio::spawn(async move {
        with_property_lock_hooked(
            &db,
            &ch,
            property,
            Duration::from_secs(5),
            |_| async { Ok::<_, AnalyticsError>(()) },
            async move {
                r2.notify_one();
                std::future::pending::<()>().await;
            },
        )
        .await
    });
    bounded("the release point", reached.notified()).await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    fx.until("the row deleted", || async { fx.rows().await == 0 })
        .await;
    fx.until("the compat lock released", || async {
        fx.advisory_free().await
    })
    .await;
    fx.cleanup().await;
}

// -- S5 ---------------------------------------------------------------------------------------

#[tokio::test]
async fn s5_the_plugin_purge_waits_for_a_live_lease_and_settles_an_expired_one() {
    let fx = fx!("sw_s5a");
    let p = &fx.w.t.app.platform;
    let search = Arc::new(wrapt_search::Search::new(wrapt_search::SearchDeps {
        db: p.db.clone(),
        graph: p.graph.clone(),
        projects: None,
    }));
    let handler = AnalyticsPluginPurge::new(fx.w.deps_with(fx.w.handle.clone()), search);
    let cx = Ctx::system("purge-test", fx.w.t.clock.clone());
    let ctx = || PurgeCtx {
        plugin: "analytics",
        cx: &cx,
    };
    fx.insert_row(Uuid::now_v7(), 120).await;
    let err = bounded("the purge", handler.purge(ctx()))
        .await
        .expect_err("a live lease fails the purge");
    assert_eq!(err.0, "a sessions write is in flight", "{err:?}");
    assert_eq!(fx.rows().await, 1);

    fx.expire().await;
    let settled = bounded("the purge", handler.purge(ctx())).await;
    if let Err(e) = settled {
        assert_ne!(e.0, "a sessions write is in flight", "{e:?}");
    }
    assert_eq!(
        fx.rows().await,
        0,
        "the expired lease was settled and removed"
    );
    fx.cleanup().await;
}

#[tokio::test]
async fn s5_a_rebuild_after_the_fence_is_set_answers_disabled_and_writes_nothing() {
    let fx = fx!("sw_s5b");
    sqlx::query("UPDATE analytics.purge_fence SET purging_since = clock_timestamp()")
        .execute(fx.pg())
        .await
        .unwrap();
    let rebuilder = session_rebuilder(fx.w.deps_with(fx.w.handle.clone()), Arc::new(DefaultRules));
    let out = rebuilder
        .rebuild_day(&fx.cx, fx.property, "2026-10-26".parse().unwrap())
        .await;
    assert_eq!(out, Err(AnalyticsError::Disabled));
    assert_eq!(fx.rows().await, 0, "no lease row is left");
    assert_eq!(
        fx.w.ch_u64("SELECT count() FROM `{db}`.sessions").await,
        0,
        "nothing was written"
    );
    assert!(fx.advisory_free().await);
    fx.cleanup().await;
}

// -- S6 ---------------------------------------------------------------------------------------

#[tokio::test]
async fn s6_an_older_writer_holding_the_advisory_lock_makes_a_newer_writer_busy() {
    let fx = fx!("sw_s6a");
    let mut older = fx.pg().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(hashtext($1), $2)")
        .bind(LOCK_NAMESPACE)
        .bind(fx.pid())
        .execute(&mut *older)
        .await
        .unwrap();
    let ran = AtomicBool::new(false);
    let busy = with_property_lock_for(
        &fx.db(),
        &fx.ch(),
        fx.property,
        Duration::from_secs(2),
        |_| async {
            ran.store(true, Ordering::SeqCst);
            Ok::<_, AnalyticsError>(())
        },
    )
    .await;
    assert_eq!(
        busy,
        Err(AnalyticsError::Conflict(WRITER_LOCK_BUSY.to_owned()))
    );
    assert!(!ran.load(Ordering::SeqCst));
    assert_eq!(fx.rows().await, 0, "a refused compat lock leaves no row");
    sqlx::query("SELECT pg_advisory_unlock(hashtext($1), $2)")
        .bind(LOCK_NAMESPACE)
        .bind(fx.pid())
        .execute(&mut *older)
        .await
        .unwrap();
    drop(older);
    let ok = with_property_lock_for(
        &fx.db(),
        &fx.ch(),
        fx.property,
        Duration::from_secs(5),
        |_| async { Ok::<_, AnalyticsError>(1) },
    )
    .await
    .unwrap();
    assert_eq!(ok, 1);
    fx.cleanup().await;
}

#[tokio::test]
async fn s6_while_a_newer_writer_runs_an_older_writer_cannot_take_the_advisory_lock() {
    let fx = fx!("sw_s6b");
    let free = with_property_lock(&fx.db(), &fx.ch(), fx.property, |_| async {
        Ok::<_, AnalyticsError>(fx.advisory_free().await)
    })
    .await
    .unwrap();
    assert!(
        !free,
        "the older writer's lock is refused while a newer writer runs"
    );
    assert!(fx.advisory_free().await, "and free again afterwards");
    fx.cleanup().await;
}
