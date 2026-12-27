//! The flag payload publication claim (plan D5, tests F1 to F6): the puts run with no
//! transaction open, a live claim makes a second job wait, a dead holder is taken over, a
//! cancelled job's put still finishes under a renewed claim, the plugin purge refuses to pass a
//! live claim, and an older release's publisher (a transaction-level advisory lock) excludes a
//! newer one in both directions.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use tokio::sync::watch;
use wrapt_ab::testing::{PublishTiming, publish_payload_with};
use wrapt_ab_api::{AbError, CreateSdkClient, SdkClientKind};

use crate::plugin::{FakeSearch, external, purge};
use crate::support::{Fx, admin};

/// A payload store whose `put` waits while the gate is closed.
struct Gate {
    inner: OnceLock<Arc<wrapt_ab::MemoryPayloadStore>>,
    closed: watch::Sender<bool>,
    waiting: AtomicUsize,
    answered: AtomicUsize,
    /// When set, only the first put of this object key waits while the gate is closed.
    only: std::sync::Mutex<Option<String>>,
}

struct GateStore(Arc<Gate>);

#[async_trait]
impl wrapt_ab::PayloadStore for GateStore {
    async fn put(&self, key: &str, body: Bytes, cache_control: &str) -> Result<(), AbError> {
        let gate = &self.0;
        let mut rx = gate.closed.subscribe();
        let hold = *rx.borrow() && {
            let mut only = gate.only.lock().unwrap();
            match only.as_deref() {
                None => true,
                Some(k) if k == key => {
                    *only = Some(String::new());
                    true
                }
                Some(_) => false,
            }
        };
        if hold {
            gate.waiting.fetch_add(1, Ordering::SeqCst);
            rx.wait_for(|closed| !*closed).await.unwrap();
            gate.waiting.fetch_sub(1, Ordering::SeqCst);
        }
        let result =
            wrapt_ab::PayloadStore::put(&**gate.inner.get().unwrap(), key, body, cache_control)
                .await;
        gate.answered.fetch_add(1, Ordering::SeqCst);
        result
    }
}

impl Gate {
    /// Holds only the next put of `object` (later puts of it pass).
    fn hold_only(&self, object: String) {
        *self.only.lock().unwrap() = Some(object);
    }

    fn open(&self) {
        self.closed.send_replace(false);
    }

    /// Waits until a put is held at the gate.
    async fn held(&self) {
        for _ in 0..600 {
            if self.waiting.load(Ordering::SeqCst) > 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("no put reached the gate");
    }
}

/// A fixture whose store starts with the gate closed.
async fn fixture() -> (Fx, Arc<Gate>) {
    let gate = Arc::new(Gate {
        inner: OnceLock::new(),
        closed: watch::channel(true).0,
        waiting: AtomicUsize::new(0),
        answered: AtomicUsize::new(0),
        only: std::sync::Mutex::new(None),
    });
    let g = gate.clone();
    let fx = Fx::with_store(move |inner| {
        g.inner.set(inner).ok();
        Arc::new(GateStore(g))
    })
    .await;
    (fx, gate)
}

/// Short claim timing for tests.
fn short() -> PublishTiming {
    PublishTiming {
        lease: Duration::from_secs(2),
        renew_every: Duration::from_millis(300),
        grace: Duration::from_millis(800),
        quarantine: Duration::from_secs(3),
    }
}

/// A server client with its first payload unpublished and its publish job not yet run.
async fn client_key(fx: &Fx) -> String {
    fx.flags
        .create_sdk_client(
            &fx.cx(admin(4)),
            CreateSdkClient {
                property: "web-app".into(),
                environment: "production".into(),
                kind: SdkClientKind::Server,
            },
        )
        .await
        .unwrap()
        .client_key
}

async fn within<T>(what: &str, f: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(30), f)
        .await
        .unwrap_or_else(|_| panic!("timed out: {what}"))
}

async fn claims(fx: &Fx) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM experiments.publish_claim")
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn live_claims(fx: &Fx) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM experiments.publish_claim WHERE lease_until > clock_timestamp()",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

async fn unpublished(fx: &Fx) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM experiments.payload WHERE published_at IS NULL")
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn insert_claim(fx: &Fx, key: &str, lease_secs: i64) {
    sqlx::query(
        "INSERT INTO experiments.publish_claim (client_key, holder, version, claimed_at, lease_until)
         VALUES ($1, gen_random_uuid(), 1, clock_timestamp(), clock_timestamp() + make_interval(secs => $2))",
    )
    .bind(key)
    .bind(lease_secs as f64)
    .execute(fx.test.admin())
    .await
    .unwrap();
}

/// F1: no transaction is open during the put; the fence row is free; the claim row exists.
#[tokio::test]
async fn the_put_runs_with_no_transaction_open() {
    let (fx, gate) = fixture().await;
    let key = client_key(&fx).await;
    let deps = fx.deps.clone();
    let k = key.clone();
    let run = tokio::spawn(async move { publish_payload_with(&deps, &k, short()).await });
    within("the put", gate.held()).await;
    // A claim renewal is a short transaction of its own, and a sample can land between its
    // statements; a transaction held across the put is older than the wait below.
    tokio::time::sleep(Duration::from_millis(900)).await;
    let idle: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_stat_activity
         WHERE datname = current_database() AND state LIKE 'idle in transaction%'
           AND now() - xact_start > interval '500 milliseconds'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        idle, 0,
        "a backend sits idle in a transaction during the put"
    );
    sqlx::query("SELECT 1 FROM experiments.purge_fence WHERE id FOR UPDATE NOWAIT")
        .execute(fx.test.admin())
        .await
        .expect("the purge fence row is free during the put");
    assert_eq!(live_claims(&fx).await, 1, "the claim row exists");
    gate.open();
    assert!(!within("the job", run).await.unwrap().unwrap());
    assert_eq!(claims(&fx).await, 0);
    assert_eq!(unpublished(&fx).await, 0);
}

/// F2: a second job while a claim is live answers busy; through the job system it snoozes
/// without using an attempt.
#[tokio::test]
async fn a_second_job_while_a_claim_is_live_snoozes() {
    let (fx, gate) = fixture().await;
    gate.open();
    let key = client_key(&fx).await;
    insert_claim(&fx, &key, 60).await;
    assert!(publish_payload_with(&fx.deps, &key, short()).await.unwrap());
    let report = fx.run_jobs(false).await;
    assert_eq!(report.snoozed, 1, "{report:?}");
    assert_eq!(report.completed, 0, "{report:?}");
    let job = fx.jobs_of("ab.publish_payload").await.remove(0);
    assert!(
        job.attempt <= 1,
        "a snooze must not use an attempt: {job:?}"
    );
    assert_eq!(unpublished(&fx).await, 1, "nothing was published");
    assert_eq!(claims(&fx).await, 1, "the live claim is untouched");
}

/// F3: a holder that died (its lease in the past) is taken over; the newest version lands at
/// both keys and is marked published once.
#[tokio::test]
async fn an_expired_claim_is_taken_over() {
    let (fx, gate) = fixture().await;
    gate.open();
    let key = client_key(&fx).await;
    insert_claim(&fx, &key, 60).await;
    sqlx::query("UPDATE experiments.publish_claim SET lease_until = clock_timestamp() - interval '1 minute'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert!(!publish_payload_with(&fx.deps, &key, short()).await.unwrap());
    assert_eq!(fx.payloads.writes().len(), 2, "{:?}", fx.payloads.writes());
    assert!(fx.payloads.get(&format!("flags/v1/{key}.json")).is_some());
    assert!(fx.payloads.get(&format!("flags/v1/{key}/1.json")).is_some());
    assert_eq!(unpublished(&fx).await, 0);
    assert_eq!(claims(&fx).await, 0);
}

/// F4: a cancelled job's put still finishes, the claim stays live (renewed) until it answers,
/// and the completion still runs.
#[tokio::test]
async fn a_cancelled_job_finishes_its_put_under_a_renewed_claim() {
    let (fx, gate) = fixture().await;
    let key = client_key(&fx).await;
    let deps = fx.deps.clone();
    let k = key.clone();
    let run = tokio::spawn(async move { publish_payload_with(&deps, &k, short()).await });
    within("the put", gate.held()).await;
    run.abort();
    // More than one lease: only renewal keeps the claim live.
    tokio::time::sleep(Duration::from_millis(4500)).await;
    assert_eq!(
        live_claims(&fx).await,
        1,
        "the claim stays live while the put is pending"
    );
    assert_eq!(gate.answered.load(Ordering::SeqCst), 0);
    gate.open();
    within("the completion", async {
        while unpublished(&fx).await > 0 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    assert_eq!(claims(&fx).await, 0);
    assert!(fx.payloads.get(&format!("flags/v1/{key}.json")).is_some());
}

/// F5: the plugin purge fails while a claim is live and deletes an expired one.
#[tokio::test]
async fn the_plugin_purge_does_not_pass_a_live_claim() {
    let (fx, gate) = fixture().await;
    gate.open();
    let key = client_key(&fx).await;
    insert_claim(&fx, &key, 60).await;
    let search = Arc::new(FakeSearch::default());
    let failure = purge(&fx, &external(true), &search).await.unwrap_err();
    assert_eq!(failure.0, "a flag payload publication is in flight");
    assert_eq!(claims(&fx).await, 1);
    sqlx::query(
        "UPDATE experiments.publish_claim SET lease_until = clock_timestamp() - interval '1 hour'",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    purge(&fx, &external(true), &search).await.unwrap();
    assert_eq!(claims(&fx).await, 0);
}

fn xact_lock_sql(try_: bool) -> &'static str {
    if try_ {
        "SELECT pg_try_advisory_xact_lock(hashtextextended('ab-publish:' || $1, 0))"
    } else {
        "SELECT pg_advisory_xact_lock(hashtextextended('ab-publish:' || $1, 0))"
    }
}

/// F6: an older publisher (a transaction-level advisory lock) makes the job wait, and a newer
/// holder's put keeps that lock key taken for the older one.
#[tokio::test]
async fn the_cross_release_fence_excludes_in_both_directions() {
    let (fx, gate) = fixture().await;
    let key = client_key(&fx).await;
    // An older publisher is in its transaction: the job answers busy and writes nothing.
    let mut older = fx.test.admin().begin().await.unwrap();
    sqlx::query(xact_lock_sql(false))
        .bind(&key)
        .execute(&mut *older)
        .await
        .unwrap();
    let busy = within(
        "a busy answer",
        publish_payload_with(&fx.deps, &key, short()),
    )
    .await
    .unwrap();
    assert!(busy, "the job must wait for the older publisher");
    assert_eq!(claims(&fx).await, 0);
    older.rollback().await.unwrap();
    // A newer holder is inside its put: an older publisher cannot take the key.
    let deps = fx.deps.clone();
    let k = key.clone();
    let run = tokio::spawn(async move { publish_payload_with(&deps, &k, short()).await });
    within("the put", gate.held()).await;
    let mut other = fx.test.admin().begin().await.unwrap();
    let got: bool = sqlx::query_scalar(xact_lock_sql(true))
        .bind(&key)
        .fetch_one(&mut *other)
        .await
        .unwrap();
    assert!(
        !got,
        "an older publisher must not run during a newer holder's put"
    );
    other.rollback().await.unwrap();
    gate.open();
    assert!(!within("the job", run).await.unwrap().unwrap());
    assert_eq!(unpublished(&fx).await, 0);
}

/// Ends the session that holds the cross-release advisory lock, as a database failover would
/// while a put is still pending in the object store.
async fn drop_advisory_locks(fx: &Fx) {
    sqlx::query(
        "SELECT pg_terminate_backend(pid) FROM pg_locks
         WHERE locktype = 'advisory' AND granted
           AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
}

async fn expire_claim(fx: &Fx, interval: &str) {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE experiments.publish_claim SET lease_until = clock_timestamp() - interval '{interval}'"
    )))
    .execute(fx.test.admin())
    .await
    .unwrap();
}

/// F7 (Astra 3): a claim that expired a moment ago does not prove its put has ended. The purge
/// fails with no object deleted until the put has landed and the holder has completed, and then
/// no payload object is left behind it.
#[tokio::test]
async fn the_purge_waits_out_the_quarantine_of_a_just_expired_claim() {
    let (fx, gate) = fixture().await;
    let key = client_key(&fx).await;
    let latest = format!("flags/v1/{key}.json");
    gate.hold_only(latest.clone());
    let deps = fx.deps.clone();
    let k = key.clone();
    let run = tokio::spawn(async move { publish_payload_with(&deps, &k, short()).await });
    within("the latest put", gate.held()).await;
    expire_claim(&fx, "1 second").await;
    run.abort();
    let search = Arc::new(FakeSearch::default());
    let ext = external(true);
    let failure = purge(&fx, &ext, &search).await.unwrap_err();
    assert_eq!(failure.0, "a flag payload publication is in flight");
    assert!(
        ext.calls.lock().unwrap().is_empty(),
        "nothing is deleted while a put may be pending: {:?}",
        ext.calls.lock().unwrap()
    );
    assert_eq!(claims(&fx).await, 1, "the claim is not deleted");
    gate.open();
    within("the completion", async {
        while claims(&fx).await > 0 || unpublished(&fx).await > 0 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    assert!(fx.payloads.get(&latest).is_some(), "the late put landed");
    purge(&fx, &ext, &search).await.unwrap();
    assert!(ext.calls.lock().unwrap().contains(&"objects"));
}

/// F8 (Astra 4): a successor does not take over a claim before the quarantine has passed; one
/// that does later writes version 2, and the old holder's stale latest put, landing after it,
/// is repaired by the retake job: the latest object ends at version 2.
#[tokio::test]
async fn a_lost_holders_stale_latest_put_is_repaired() {
    let (fx, gate) = fixture().await;
    let key = client_key(&fx).await;
    let latest = format!("flags/v1/{key}.json");
    gate.hold_only(latest.clone());
    let deps = fx.deps.clone();
    let k = key.clone();
    let holder = tokio::spawn(async move { publish_payload_with(&deps, &k, short()).await });
    within("the latest put", gate.held()).await;
    // The holder's database session is gone and its claim just expired: its put may still be
    // in flight, so a successor must wait.
    drop_advisory_locks(&fx).await;
    expire_claim(&fx, "1 second").await;
    assert!(
        publish_payload_with(&fx.deps, &key, short()).await.unwrap(),
        "a successor must answer busy within the quarantine"
    );
    assert_eq!(unpublished(&fx).await, 1);
    expire_claim(&fx, "1 hour").await;
    crate::flags::make_flag(
        &fx,
        "new-checkout",
        wrapt_ab_api::FlagType::Boolean,
        serde_json::json!(false),
    )
    .await;
    assert!(!publish_payload_with(&fx.deps, &key, short()).await.unwrap());
    assert_eq!(payload_version(&fx, &latest), "2");
    assert_eq!(v2_unpublished(&fx).await, 0);
    // The old holder's put lands over version 2.
    gate.open();
    assert!(!within("the old holder", holder).await.unwrap().unwrap());
    assert_eq!(payload_version(&fx, &latest), "1", "the stale put landed");
    drain_publish_jobs(&fx).await;
    assert_eq!(
        payload_version(&fx, &latest),
        "2",
        "{:?}",
        fx.payloads.writes()
    );
    assert_eq!(v2_unpublished(&fx).await, 0);
    assert_eq!(claims(&fx).await, 0);
}

/// Runs the publish jobs until none is left: a job that met a live claim snoozes for the busy
/// delay, so the clock moves past it and the drain runs again. One drain round runs the jobs
/// concurrently, and which of them meets the claim first is not fixed.
async fn drain_publish_jobs(fx: &Fx) {
    for _ in 0..10 {
        let report = fx.run_jobs(true).await;
        if report.snoozed == 0 {
            return;
        }
        let later = wrapt_core::Clock::now(&*fx.clock).as_microsecond() + 20_000_000;
        fx.clock
            .set(wrapt_core::Timestamp::from_microsecond(later).unwrap());
    }
    panic!("the publish jobs still snooze after ten rounds");
}

async fn v2_unpublished(fx: &Fx) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM experiments.payload WHERE version = 2 AND published_at IS NULL",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

fn payload_version(fx: &Fx, object: &str) -> String {
    let stored = fx.payloads.get(object).unwrap();
    let body: serde_json::Value = serde_json::from_slice(&stored.body).unwrap();
    body["payload_version"].as_str().unwrap().to_owned()
}
