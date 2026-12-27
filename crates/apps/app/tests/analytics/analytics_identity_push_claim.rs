//! The identity push's claim (plan `db-external-calls-rest` D1, tests I1 to I9): no Postgres
//! transaction is open while ClickHouse is written, a push works in bounded windows, a push that
//! died is recovered once, and the erasure delete job, the plugin purge and the release repair
//! keep an erased person out of ClickHouse whatever order the writers finish in.
//!
//! This binary lives in `wrapt-app` because the identity deps, the privacy handler and the plugin
//! purge need the composed platform. Needs `WRAPT_TEST_DATABASE_URL`, `WRAPT_TEST_CLICKHOUSE_*`
//! and `WRAPT_TEST_S3_*` (each test skips without them and fails under `CI`). Fictional data only.
//!
//! Test I3 and I5 crash a push by aborting its task at a gate, as a dead process would leave it.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::support;

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use support::analytics_world::{World, world_in_memory};
use tokio::sync::Notify;
use uuid::Uuid;
use wrapt_analytics::{
    AnalyticsPluginPurge, AnalyticsPrivacy, IdentityDeps, PushGate, PushProbe, push_pending,
    push_pending_with, run_erasure_delete,
};
use wrapt_analytics_ingest::ids::person_id_for_user;
use wrapt_core::Ctx;
use wrapt_plugins_api::{PluginPurge, PurgeCtx};
use wrapt_privacy_api::{
    EraseMode, LegalHolds, PrivacyCtx, PrivacyHandler, SubjectIdentifiers, SubjectKind,
};

const NS: &str = "acme.example";
const BOUND: Duration = Duration::from_secs(30);

async fn bounded<F: Future>(what: &str, f: F) -> F::Output {
    match tokio::time::timeout(BOUND, f).await {
        Ok(out) => out,
        Err(_) => panic!("{what} did not finish within 30 s"),
    }
}

/// A gate the test holds a push at: `entered` fires when the push arrives, `open` lets it go.
#[derive(Default)]
struct Gate {
    entered: Notify,
    open: Notify,
    claim: Mutex<Option<Uuid>>,
    /// Set once the gate held a push: later windows of the same push pass through.
    used: std::sync::atomic::AtomicBool,
}

impl Gate {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn hook(self: &Arc<Self>) -> PushGate {
        let g = self.clone();
        hook(move |claim| {
            let g = g.clone();
            async move {
                if g.used.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    return;
                }
                *g.claim.lock().unwrap() = Some(claim);
                g.entered.notify_one();
                g.open.notified().await;
            }
        })
    }

    async fn wait_entered(&self) {
        bounded("the push reaching its gate", self.entered.notified()).await;
    }

    fn release(&self) {
        self.open.notify_one();
    }
}

fn hook<F, Fut>(f: F) -> PushGate
where
    F: Fn(Uuid) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    Arc::new(move |claim| Box::pin(f(claim)))
}

type Push = tokio::task::JoinHandle<
    Result<wrapt_analytics::PushReport, wrapt_analytics_api::AnalyticsError>,
>;

struct Fx {
    w: World,
    cx: Ctx,
}

impl Fx {
    async fn new(name: &str) -> Option<Self> {
        let w = world_in_memory(name).await?;
        let cx = Ctx::system("identity-push-claim-test", w.t.clock.clone());
        sqlx::query(
            "INSERT INTO analytics.property (slug, name, kind, namespace, timezone, created_at, updated_at, project_id)
             VALUES ('acme-web', 'Acme web', 'web', 'acme.example', 'UTC', now(), now(), '01930000-0000-7000-8000-00000000de01')",
        )
        .execute(w.t.test.admin())
        .await
        .unwrap();
        // A fence row, so "the fence row is free" means something.
        sqlx::query("INSERT INTO analytics.purge_fence (id) VALUES (true) ON CONFLICT DO NOTHING")
            .execute(w.t.test.admin())
            .await
            .unwrap();
        Some(Self { w, cx })
    }

    fn pg(&self) -> &sqlx::PgPool {
        self.w.t.test.admin()
    }

    fn deps(&self) -> wrapt_analytics::AnalyticsDeps {
        self.w.deps_with(self.w.handle.clone())
    }

    fn identity_deps(&self) -> IdentityDeps {
        let p = &self.w.t.app.platform;
        IdentityDeps {
            base: self.deps(),
            events: p.events.clone(),
            privacy: Some(Arc::new(p.privacy.clone())),
            email_pepper: None,
        }
    }

    fn spawn_push(&self, probe: PushProbe) -> Push {
        let deps = self.identity_deps();
        let cx = self.cx.clone();
        tokio::spawn(async move { push_pending_with(&deps, &cx, &probe).await })
    }

    /// A person row in Postgres whose id is the pseudonym of `user` in `NS`, with the next `seq`.
    async fn person(&self, user: Uuid) -> Uuid {
        let id = person_id_for_user(NS, &user.to_string());
        sqlx::query(
            "INSERT INTO analytics.person (person_id, namespace, user_id, first_seen, seq, created_at, updated_at)
             VALUES ($1, $2, $3, now(), nextval('analytics.identity_seq'), now(), now())",
        )
        .bind(id)
        .bind(NS)
        .bind(user.to_string())
        .execute(self.pg())
        .await
        .unwrap();
        id
    }

    async fn persons(&self, n: u128) -> Vec<(Uuid, Uuid)> {
        let mut out = Vec::new();
        for i in 0..n {
            let user = Uuid::from_u128(0x0190_b0a1_0000_7000_8000_0000_0000_0100 + i);
            out.push((user, self.person(user).await));
        }
        out
    }

    async fn pushed_seq(&self) -> i64 {
        sqlx::query_scalar("SELECT pushed_seq FROM analytics.identity_state")
            .fetch_one(self.pg())
            .await
            .unwrap()
    }

    async fn max_seq(&self) -> i64 {
        sqlx::query_scalar("SELECT max(seq) FROM analytics.person")
            .fetch_one(self.pg())
            .await
            .unwrap()
    }

    async fn claims(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM analytics.identity_push_claim")
            .fetch_one(self.pg())
            .await
            .unwrap()
    }

    async fn expire_claims(&self) {
        sqlx::query(
            "UPDATE analytics.identity_push_claim SET lease_until = clock_timestamp() - interval '1 second'",
        )
        .execute(self.pg())
        .await
        .unwrap();
    }

    async fn ch(&self, sql: &str) -> u64 {
        self.w.ch_u64(&sql.replace("{db}", &self.w.db)).await
    }

    async fn ch_exec(&self, sql: &str) {
        self.w
            .handle
            .execute(&sql.replace("{db}", &self.w.db))
            .await
            .unwrap();
    }

    /// Live rows of `person` in ClickHouse `persons` (after `FINAL`).
    async fn live(&self, person: Uuid) -> u64 {
        self.ch(&format!(
            "SELECT count() FROM `{{db}}`.persons FINAL WHERE person_id = '{person}' AND is_deleted = 0"
        ))
        .await
    }

    /// 1 when the newest version of `person` in `persons` is a tombstone (`FINAL` hides it).
    async fn deleted(&self, person: Uuid) -> u64 {
        self.ch(&format!(
            "SELECT toUInt64(argMax(is_deleted, version)) FROM `{{db}}`.persons WHERE person_id = '{person}'"
        ))
        .await
    }

    fn subject(user: Uuid) -> SubjectIdentifiers {
        let mut s = SubjectIdentifiers::new(SubjectKind::Visitor);
        s.user_ids.push(user);
        s
    }

    async fn erase(&self, user: Uuid, request: u128) {
        let cx = PrivacyCtx::system(
            "analytics",
            self.w.t.clock.clone(),
            LegalHolds::empty(),
            Some(Uuid::from_u128(request)),
        );
        AnalyticsPrivacy::new(self.deps())
            .erase(&cx, &Self::subject(user), EraseMode::Delete)
            .await
            .unwrap();
    }

    async fn open_requests(&self) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM analytics.erasure_request WHERE clickhouse_done_at IS NULL",
        )
        .fetch_one(self.pg())
        .await
        .unwrap()
    }

    /// While a push is held at a gate no transaction of it is open (checks (a) to (d)).
    async fn assert_no_transaction_open(&self) {
        let mut tx = self.pg().begin().await.unwrap();
        sqlx::query("SELECT 1 FROM analytics.identity_state WHERE id FOR UPDATE NOWAIT")
            .execute(&mut *tx)
            .await
            .expect("(a) the identity_state row is free");
        sqlx::query("SELECT 1 FROM analytics.purge_fence WHERE id FOR UPDATE NOWAIT")
            .execute(&mut *tx)
            .await
            .expect("(b) the purge fence row is free");
        tx.rollback().await.unwrap();
        let idle: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity
              WHERE datname = current_database() AND pid <> pg_backend_pid()
                AND state LIKE 'idle in transaction%'",
        )
        .fetch_one(self.pg())
        .await
        .unwrap();
        assert_eq!(idle, 0, "(c) no backend idles in a transaction");
        assert_eq!(self.claims().await, 1, "(d) the claim row exists");
    }

    async fn cleanup(&self) {
        self.w.cleanup().await;
    }
}

async fn join(push: Push) -> wrapt_analytics::PushReport {
    bounded("the push", push).await.unwrap().unwrap()
}

async fn crash(push: Push) {
    push.abort();
    let _ = bounded("the aborted push", push).await;
}

macro_rules! fx {
    ($name:literal) => {
        match Fx::new($name).await {
            Some(fx) => fx,
            None => return,
        }
    };
}

// -- I1 ---------------------------------------------------------------------------------------

#[tokio::test]
async fn i1_no_transaction_is_open_while_clickhouse_is_written() {
    let fx = fx!("ipc_i1");
    fx.persons(2).await;
    let gate = Gate::new();
    let push = fx.spawn_push(PushProbe {
        before_insert: Some(gate.hook()),
        ..PushProbe::default()
    });
    gate.wait_entered().await;
    fx.assert_no_transaction_open().await;
    gate.release();
    assert_eq!(join(push).await.persons, 2);
    assert_eq!(fx.claims().await, 0);
    assert_eq!(fx.pushed_seq().await, fx.max_seq().await);
    fx.cleanup().await;
}

// -- I2 ---------------------------------------------------------------------------------------

#[tokio::test]
async fn i2_a_push_works_in_bounded_windows() {
    let fx = fx!("ipc_i2");
    fx.persons(11).await;
    let seen: Arc<Mutex<Vec<Uuid>>> = Arc::new(Mutex::new(Vec::new()));
    let record = seen.clone();
    let report = push_pending_with(
        &fx.identity_deps(),
        &fx.cx,
        &PushProbe {
            window: Some(5),
            before_insert: Some(hook(move |claim| {
                let record = record.clone();
                async move { record.lock().unwrap().push(claim) }
            })),
            ..PushProbe::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(report.persons, 11);
    let mut ids = seen.lock().unwrap().clone();
    assert_eq!(ids.len(), 3, "windows of 5, 5 and 1: {ids:?}");
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), 3, "each window has its own claim");
    assert_eq!(fx.pushed_seq().await, fx.max_seq().await);
    assert_eq!(fx.claims().await, 0);
    assert_eq!(fx.live_persons().await, 11);
    fx.cleanup().await;
}

impl Fx {
    async fn live_persons(&self) -> u64 {
        self.ch("SELECT count() FROM `{db}`.persons FINAL WHERE is_deleted = 0")
            .await
    }
}

// -- I3 ---------------------------------------------------------------------------------------

#[tokio::test]
async fn i3_a_push_that_died_before_its_completion_is_recovered_and_repushed_once() {
    let fx = fx!("ipc_i3");
    fx.persons(3).await;
    let gate = Gate::new();
    let push = fx.spawn_push(PushProbe {
        before_complete: Some(gate.hook()),
        ..PushProbe::default()
    });
    gate.wait_entered().await;
    crash(push).await;
    assert_eq!(fx.claims().await, 1, "the claim stays");
    assert_eq!(fx.pushed_seq().await, 0, "the watermark did not move");
    assert_eq!(fx.live_persons().await, 3, "the inserts had landed");
    fx.expire_claims().await;
    let report = bounded(
        "the recovering push",
        push_pending(&fx.identity_deps(), &fx.cx),
    )
    .await
    .unwrap();
    assert_eq!(report.persons, 3, "the same window is pushed again");
    assert_eq!(fx.claims().await, 0);
    assert_eq!(fx.pushed_seq().await, fx.max_seq().await);
    assert_eq!(
        fx.ch("SELECT count() FROM `{db}`.persons FINAL").await,
        3,
        "each key once"
    );
    // Each key sits at the version of its seq.
    let versions = fx
        .ch("SELECT count() FROM `{db}`.persons FINAL WHERE version = 0")
        .await;
    assert_eq!(versions, 0);
    fx.cleanup().await;
}

// -- I4 ---------------------------------------------------------------------------------------

#[tokio::test]
async fn i4_an_erasure_during_an_in_flight_batch_waits_and_the_person_ends_deleted() {
    let fx = fx!("ipc_i4");
    let user = Uuid::from_u128(0x0190_b0a1_0000_7000_8000_0000_0000_0401);
    let person = fx.person(user).await;
    let gate = Gate::new();
    let push = fx.spawn_push(PushProbe {
        before_insert: Some(gate.hook()),
        ..PushProbe::default()
    });
    gate.wait_entered().await;
    fx.erase(user, 0x401).await;
    let run = bounded("the delete job", run_erasure_delete(&fx.deps(), &fx.cx))
        .await
        .unwrap();
    assert!(run.busy, "a live claim makes the delete job wait: {run:?}");
    assert_eq!(fx.open_requests().await, 1, "nothing was marked done");
    gate.release();
    join(push).await;
    let run = bounded("the delete job", run_erasure_delete(&fx.deps(), &fx.cx))
        .await
        .unwrap();
    assert!(!run.busy);
    assert_eq!(run.requests, 1);
    assert_eq!(fx.open_requests().await, 0);
    assert_eq!(
        fx.live(person).await,
        0,
        "the person is not live in ClickHouse"
    );
    assert_eq!(fx.deleted(person).await, 1, "its row is is_deleted = 1");
    fx.cleanup().await;
}

// -- I5 ---------------------------------------------------------------------------------------

#[tokio::test]
async fn i5_the_erasure_barrier_recovers_an_expired_claim_and_the_delete_job_tombstones_what_landed()
 {
    let fx = fx!("ipc_i5");
    let user = Uuid::from_u128(0x0190_b0a1_0000_7000_8000_0000_0000_0501);
    let person = fx.person(user).await;
    let gate = Gate::new();
    let push = fx.spawn_push(PushProbe {
        after_insert: Some(gate.hook()),
        ..PushProbe::default()
    });
    gate.wait_entered().await;
    crash(push).await;
    assert_eq!(fx.claims().await, 1, "the claim stays after the crash");
    assert_eq!(fx.live(person).await, 1, "the insert had landed");
    fx.erase(user, 0x501).await;
    let run = bounded(
        "the busy delete job",
        run_erasure_delete(&fx.deps(), &fx.cx),
    )
    .await
    .unwrap();
    assert!(run.busy, "the claim is still live");
    fx.expire_claims().await;
    let run = bounded("the delete job", run_erasure_delete(&fx.deps(), &fx.cx))
        .await
        .unwrap();
    assert!(!run.busy);
    assert_eq!(run.requests, 1);
    assert_eq!(fx.claims().await, 0, "the barrier recovered the claim");
    assert_eq!(fx.live(person).await, 0);
    assert_eq!(fx.deleted(person).await, 1);
    fx.cleanup().await;
}

// -- I6 ---------------------------------------------------------------------------------------

#[tokio::test]
async fn i6_a_live_claim_makes_a_second_push_return_empty_and_a_lost_claim_advances_nothing() {
    let fx = fx!("ipc_i6");
    fx.persons(2).await;
    let gate = Gate::new();
    let first = fx.spawn_push(PushProbe {
        before_insert: Some(gate.hook()),
        ..PushProbe::default()
    });
    gate.wait_entered().await;
    let second = bounded("the second push", push_pending(&fx.identity_deps(), &fx.cx))
        .await
        .unwrap();
    assert_eq!(second, wrapt_analytics::PushReport::default());
    assert_eq!(fx.claims().await, 1, "the live claim is untouched");
    gate.release();
    assert_eq!(join(first).await.persons, 2);
    assert_eq!(fx.pushed_seq().await, fx.max_seq().await);

    // A claim lost to a settler: the pusher's completion finds no claim and advances nothing, so
    // the same call reads the window again and pushes it a second time (idempotent in ClickHouse).
    fx.persons_after(2).await;
    let gate = Gate::new();
    let held = fx.spawn_push(PushProbe {
        before_complete: Some(gate.hook()),
        ..PushProbe::default()
    });
    gate.wait_entered().await;
    let before = fx.pushed_seq().await;
    sqlx::query("DELETE FROM analytics.identity_push_claim")
        .execute(fx.pg())
        .await
        .unwrap();
    gate.release();
    let report = join(held).await;
    assert_eq!(
        report.persons, 4,
        "the lost window (2) and its second push (2)"
    );
    assert!(before < fx.max_seq().await);
    assert_eq!(fx.pushed_seq().await, fx.max_seq().await);
    assert_eq!(fx.claims().await, 0);
    assert_eq!(fx.live_persons().await, 4, "each key once");
    fx.cleanup().await;
}

impl Fx {
    /// Two more persons (distinct users from [`Fx::persons`]).
    async fn persons_after(&self, n: u128) {
        for i in 0..n {
            self.person(Uuid::from_u128(
                0x0190_b0a1_0000_7000_8000_0000_0000_0900 + i,
            ))
            .await;
        }
    }
}

// -- I7 ---------------------------------------------------------------------------------------

fn purge_handler(fx: &Fx) -> AnalyticsPluginPurge {
    let p = &fx.w.t.app.platform;
    let search = Arc::new(wrapt_search::Search::new(wrapt_search::SearchDeps {
        db: p.db.clone(),
        graph: p.graph.clone(),
        projects: None,
    }));
    AnalyticsPluginPurge::new(fx.deps(), search)
}

async fn insert_claim(fx: &Fx, lease_seconds: i64) {
    sqlx::query(
        "INSERT INTO analytics.identity_push_claim (id, lower_seq, upper_seq, persons, claimed_at, lease_until)
         VALUES ($1, 0, 1, '{}', clock_timestamp(), clock_timestamp() + $2 * interval '1 second')",
    )
    .bind(Uuid::now_v7())
    .bind(lease_seconds)
    .execute(fx.pg())
    .await
    .unwrap();
}

#[tokio::test]
async fn i7_the_plugin_purge_refuses_a_live_claim_and_settles_an_expired_one() {
    let fx = fx!("ipc_i7");
    let handler = purge_handler(&fx);
    let cx = Ctx::system("purge-test", fx.w.t.clock.clone());
    let ctx = || PurgeCtx {
        plugin: "analytics",
        cx: &cx,
    };
    insert_claim(&fx, 120).await;
    let live = bounded("the purge", handler.purge(ctx())).await;
    let err = live.expect_err("a live claim fails the purge");
    assert_eq!(err.0, "an identity push is in flight", "{err:?}");
    assert_eq!(fx.claims().await, 1);

    fx.expire_claims().await;
    let settled = bounded("the purge", handler.purge(ctx())).await;
    if let Err(e) = settled {
        assert_ne!(e.0, "an identity push is in flight", "{e:?}");
    }
    assert_eq!(
        fx.claims().await,
        0,
        "the expired claim was settled and removed"
    );
    fx.cleanup().await;
}

// -- I8 ---------------------------------------------------------------------------------------

async fn release_repair(fx: &Fx, how: &str) {
    let user = Uuid::from_u128(0x0190_b0a1_0000_7000_8000_0000_0000_0801);
    let person = fx.person(user).await;
    let gate = Gate::new();
    let push = fx.spawn_push(PushProbe {
        before_insert: Some(gate.hook()),
        ..PushProbe::default()
    });
    gate.wait_entered().await;
    if how == "erasure" {
        fx.erase(user, 0x801).await;
        // An older release's delete job: no barrier, it marks the request done.
        sqlx::query("UPDATE analytics.erasure_request SET clickhouse_done_at = now()")
            .execute(fx.pg())
            .await
            .unwrap();
    } else {
        // Retention expiry deletes the person from Postgres.
        sqlx::query("DELETE FROM analytics.person WHERE person_id = $1")
            .bind(person)
            .execute(fx.pg())
            .await
            .unwrap();
    }
    gate.release();
    join(push).await;
    assert_eq!(fx.claims().await, 0);
    assert_eq!(fx.live(person).await, 0, "{how}: the person is not live");
    assert_eq!(fx.deleted(person).await, 1, "{how}: is_deleted = 1");
}

#[tokio::test]
async fn i8_the_release_repair_tombstones_a_person_erased_while_the_batch_was_in_flight() {
    let fx = fx!("ipc_i8a");
    release_repair(&fx, "erasure").await;
    fx.cleanup().await;
}

#[tokio::test]
async fn i8_the_release_repair_tombstones_a_person_expired_while_the_batch_was_in_flight() {
    let fx = fx!("ipc_i8b");
    release_repair(&fx, "expiry").await;
    fx.cleanup().await;
}

// -- I9 ---------------------------------------------------------------------------------------

#[tokio::test]
async fn i9_a_clickhouse_error_keeps_the_claim_until_the_queries_of_the_push_ended() {
    let fx = fx!("ipc_i9");
    fx.persons(2).await;
    // Every insert into `persons` fails while the constraint exists.
    fx.ch_exec("ALTER TABLE `{db}`.persons ADD CONSTRAINT never_ok CHECK 0")
        .await;
    // The error comes while a query of the push still runs on the server.
    let ch = fx.w.handle.clone();
    let stray: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>> = Arc::new(Mutex::new(None));
    let keep = stray.clone();
    let probe = PushProbe {
        before_insert: Some(hook(move |claim| {
            let ch = ch.clone();
            let keep = keep.clone();
            async move {
                let prefix = format!("analytics-identity-push-{}-stray-", claim.hyphenated());
                let tagged = ch.tagged(&prefix);
                *keep.lock().unwrap() = Some(tokio::spawn(async move {
                    let _ = tagged.execute("SELECT sleep(3) FORMAT Null").await;
                }));
                for _ in 0..100 {
                    let running: u64 = ch
                        .client()
                        .query_raw(&format!(
                            "SELECT count() FROM system.processes WHERE startsWith(query_id, '{prefix}')"
                        ))
                        .fetch_one()
                        .await
                        .unwrap();
                    if running > 0 {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        })),
        ..PushProbe::default()
    };
    let failed = bounded(
        "the failing push",
        push_pending_with(&fx.identity_deps(), &fx.cx, &probe),
    )
    .await;
    assert!(failed.is_err(), "the insert is refused: {failed:?}");
    assert_eq!(
        fx.claims().await,
        1,
        "a query of the push still runs: the claim stays"
    );
    assert_eq!(fx.pushed_seq().await, 0);
    // The stray query ends, the constraint goes; the lease runs out and the next push recovers.
    let task = stray.lock().unwrap().take().unwrap();
    bounded("the stray query", task).await.unwrap();
    fx.ch_exec("ALTER TABLE `{db}`.persons DROP CONSTRAINT never_ok")
        .await;
    let busy = push_pending(&fx.identity_deps(), &fx.cx).await.unwrap();
    assert_eq!(
        busy,
        wrapt_analytics::PushReport::default(),
        "the claim is live"
    );
    fx.expire_claims().await;
    let done = bounded(
        "the recovering push",
        push_pending(&fx.identity_deps(), &fx.cx),
    )
    .await
    .unwrap();
    assert_eq!(done.persons, 2);
    assert_eq!(fx.claims().await, 0);
    assert_eq!(fx.pushed_seq().await, fx.max_seq().await);

    // Nothing runs on the server after an error: the claim is released at once.
    fx.persons_after(1).await;
    fx.ch_exec("ALTER TABLE `{db}`.persons ADD CONSTRAINT never_ok CHECK 0")
        .await;
    let before = fx.pushed_seq().await;
    let failed = bounded(
        "the failing push",
        push_pending(&fx.identity_deps(), &fx.cx),
    )
    .await;
    assert!(failed.is_err());
    assert_eq!(fx.claims().await, 0, "the claim is released at once");
    assert_eq!(fx.pushed_seq().await, before);
    fx.ch_exec("ALTER TABLE `{db}`.persons DROP CONSTRAINT never_ok")
        .await;
    let again = push_pending(&fx.identity_deps(), &fx.cx).await.unwrap();
    assert_eq!(
        again.persons, 1,
        "the failed window is tried again on the next run"
    );
    fx.cleanup().await;
}
