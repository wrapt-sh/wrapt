//! Shared test support: statements as the superuser, as a schema role through a `Tx`, and as
//! `harness_migrator`.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;
use sqlx::{AssertSqlSafe, Executor, PgPool};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::actor::Actor;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::refs::Ref;
use wrapt_core::time::Clock;
use wrapt_db::{Schema, Tx};
use wrapt_events::{
    AclSnapshot, Emitter, EventDraft, EventSpec, Events, ModuleEvents, Subject, UpcastError,
};
use wrapt_testkit::{TestDb, manual_clock};

pub const WIDGETS: Schema = Schema::new("fx_widgets");
pub const GADGETS: Schema = Schema::new("fx_gadgets");

pub const E1: &str = "00000000-0000-7000-8000-000000000001";
pub const E2: &str = "00000000-0000-7000-8000-000000000002";
pub const USER: &str = "00000000-0000-7000-8000-0000000000aa";

/// A request context for a fictional user.
pub fn ctx() -> Ctx {
    let clock: Arc<dyn Clock> = manual_clock();
    let user_id = UserId::from_uuid(Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0001));
    let principal = Principal::new(user_id, Role::Member, PrincipalKind::Session);
    Ctx::builder(Actor::User { user_id }, principal, clock)
        .build()
        .unwrap()
}

/// The SQLSTATE and constraint of a failed statement.
pub type Failure = (String, Option<String>);

fn failure(e: &sqlx::Error) -> Failure {
    let db = e.as_database_error().expect("a database error");
    (
        db.code().expect("a sqlstate").to_string(),
        db.constraint().map(str::to_owned),
    )
}

/// Runs `sql` as the superuser.
pub async fn run(pool: &PgPool, sql: &str) -> Result<(), Failure> {
    sqlx::raw_sql(AssertSqlSafe(sql.to_owned()))
        .execute(pool)
        .await
        .map(|_| ())
        .map_err(|e| failure(&e))
}

pub async fn ok(pool: &PgPool, sql: &str) {
    if let Err(e) = run(pool, sql).await {
        panic!("expected success, got {e:?}: {sql}");
    }
}

pub async fn code(pool: &PgPool, sql: &str) -> String {
    match run(pool, sql).await {
        Ok(()) => panic!("expected a failure: {sql}"),
        Err((code, _)) => code,
    }
}

/// Runs `sql` in a transaction as the role of `schema` (through `Tx`), rolled back afterwards.
pub async fn as_role(test: &TestDb, schema: &Schema, sql: &str) -> Result<(), Failure> {
    let mut tx = Tx::begin(test.db(), schema.clone(), &ctx()).await.unwrap();
    let result = sqlx::raw_sql(AssertSqlSafe(sql.to_owned()))
        .execute(&mut *tx)
        .await
        .map(|_| ())
        .map_err(|e| failure(&e));
    let _ = tx.rollback().await;
    result
}

pub async fn role_ok(test: &TestDb, schema: &Schema, sql: &str) {
    if let Err(e) = as_role(test, schema, sql).await {
        panic!("expected success as {}, got {e:?}: {sql}", schema.role());
    }
}

/// The statement must fail with `permission denied` (42501) for the role.
pub async fn role_denied(test: &TestDb, schema: &Schema, sql: &str) {
    match as_role(test, schema, sql).await {
        Err((code, _)) => assert_eq!(code, "42501", "{}: {sql}", schema.role()),
        Ok(()) => panic!("expected permission denied as {}: {sql}", schema.role()),
    }
}

/// Runs the statements in one transaction as `harness_migrator` through the superuser pool.
pub async fn as_migrator(pool: &PgPool, statements: &[&str]) {
    let mut conn = pool.acquire().await.unwrap();
    (&mut *conn).execute("BEGIN").await.unwrap();
    (&mut *conn)
        .execute("SET LOCAL ROLE harness_migrator")
        .await
        .unwrap();
    for s in statements {
        (&mut *conn)
            .execute(AssertSqlSafe((*s).to_owned()))
            .await
            .unwrap_or_else(|e| panic!("{s}: {e}"));
    }
    (&mut *conn).execute("COMMIT").await.unwrap();
}

/// A minimal valid `events.outbox` row at `occurred_at` (SQL text).
pub fn outbox_row(id: &str, occurred_at: &str) -> String {
    format!(
        "INSERT INTO events.outbox (id, occurred_at, type, schema_version, module, actor, \
         subject_ref, subject_id, payload, acl, correlation_id) VALUES ('{id}', '{occurred_at}', \
         'widgets.widget.created', 1, 'widgets', '{{}}', 'WG-1', '{E1}', '{{}}', '{{}}', '{E2}')"
    )
}

/// A minimal valid row for `audit.entry` or `audit.agent_call`.
pub fn audit_row(table: &str, id: &str, occurred_at: &str) -> String {
    format!(
        "INSERT INTO {table} (id, occurred_at, category, action, actor, outcome) VALUES \
         ('{id}', '{occurred_at}', 'security', 'sign_in', '{{}}', 'success')"
    )
}

/// The schema constant of the fixture platform module (no database objects of its own).
pub const FXPLAT: Schema = Schema::new("fxplat");

#[derive(Serialize, JsonSchema)]
pub struct WidgetCreated {
    pub title: String,
}

#[derive(Serialize, JsonSchema)]
pub struct GadgetUpdatedV1 {
    pub title: String,
}

#[derive(Serialize, JsonSchema)]
pub struct GadgetUpdatedV2 {
    pub name: String,
}

#[derive(Serialize, JsonSchema)]
pub struct ThingHappened {
    pub what: String,
}

pub const WIDGET_CREATED: &str = "widgets.widget.created";
pub const GADGET_UPDATED: &str = "gadgets.gadget.updated";
pub const THING_HAPPENED: &str = "fxplat.thing.happened";

/// `title` becomes `name`.
pub fn gadget_v1_to_v2(mut v: Value) -> Result<Value, UpcastError> {
    let o = v
        .as_object_mut()
        .ok_or_else(|| UpcastError::new("not an object"))?;
    let title = o
        .remove("title")
        .ok_or_else(|| UpcastError::new("title is missing"))?;
    o.insert("name".into(), title);
    Ok(v)
}

/// The fixture registry: `widgets` and `gadgets` emit themselves, `fxplat` is a platform module.
pub fn fixture_events() -> Events {
    Events::builder()
        .module(ModuleEvents {
            schema: WIDGETS,
            module: "widgets",
            emitter: Emitter::Module,
            events: vec![EventSpec::new(WIDGET_CREATED).version::<WidgetCreated>(1)],
            describer: None,
        })
        .module(ModuleEvents {
            schema: GADGETS,
            module: "gadgets",
            emitter: Emitter::Module,
            events: vec![
                EventSpec::new(GADGET_UPDATED)
                    .version::<GadgetUpdatedV1>(1)
                    .version_upcast::<GadgetUpdatedV2>(2, gadget_v1_to_v2),
            ],
            describer: None,
        })
        .module(ModuleEvents {
            schema: FXPLAT,
            module: "fxplat",
            emitter: Emitter::Platform,
            events: vec![EventSpec::new(THING_HAPPENED).version::<ThingHappened>(1)],
            describer: None,
        })
        .build()
        .expect("the fixture registry is valid")
}

/// A subject `WG-1` at version 3.
pub fn subject() -> Subject {
    Subject {
        reference: "WG-1".parse::<Ref>().expect("a valid ref"),
        id: Uuid::parse_str(E1).expect("a uuid"),
        version: Some(wrapt_core::Version::try_from(3).expect("a version")),
    }
}

/// A `widgets.widget.created` draft.
pub fn widget_draft() -> EventDraft {
    EventDraft::new(
        WIDGET_CREATED,
        subject(),
        &WidgetCreated {
            title: "A widget".into(),
        },
        AclSnapshot::org(),
    )
    .expect("a serialisable payload")
}

/// A `Db` with `n` connections, each running as `harness_app`, for tests that need more than the
/// four of `TestDb::db()`.
pub fn big_db(test: &TestDb, n: u32) -> wrapt_db::Db {
    let pool = wrapt_db::Db::pool_options(n, std::time::Duration::from_secs(30))
        .after_connect(|conn, _meta| {
            Box::pin(async move {
                sqlx::raw_sql("SET SESSION AUTHORIZATION harness_app")
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .connect_lazy_with(test.connect_options());
    wrapt_db::Db::from_pool(pool, std::time::Duration::from_secs(10))
}

/// Inserts `n` bare outbox rows through the admin pool, `occurred_at = now() - i seconds` for
/// `i` in `1..=n` (so the oldest row has the largest `i`), all unpublished.
pub async fn insert_rows(pool: &PgPool, n: i32) {
    ok(
        pool,
        &format!(
            "INSERT INTO events.outbox (id, occurred_at, type, schema_version, module, actor, \
             subject_ref, subject_id, payload, acl, correlation_id) \
             SELECT gen_random_uuid(), now() - make_interval(secs => i), \
             'widgets.widget.created', 1, 'widgets', '{{}}', 'WG-1', '{E1}', '{{}}', '{{}}', '{E2}' \
             FROM generate_series(1, {n}) AS i"
        ),
    )
    .await;
}

// ---------------------------------------------------------------------------------------------
// The typed consumer wake (perf audit F9): running consumers and a listener on the test's
// runtime. Use `#[tokio::test]` (current thread) when a test counts statements.

pub mod wired {
    #![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

    use std::future::Future;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use futures_core::future::BoxFuture;
    use sqlx::Row;
    use tokio::sync::watch;
    use tokio::task::JoinHandle;
    use tokio::time::timeout;
    use wrapt_db::Tx;
    use wrapt_events::feed::LISTENER_APPLICATION_NAME;
    use wrapt_events::{
        ConsumerSpec, ConsumerWakes, Emitter, Event, EventFilter, EventHandler, EventSpec, Events,
        FeedListener, HandlerCtx, HandlerError, ModuleEvents, OnFailure,
    };
    use wrapt_testkit::TestDb;

    use super::{
        GADGET_UPDATED, GADGETS, GadgetUpdatedV1, WIDGET_CREATED, WIDGETS, WidgetCreated, ctx,
        subject, widget_draft,
    };

    /// Records the `feed_seq`s it accepted; can defer the first event it gets once.
    pub struct Seen {
        handled: Mutex<Vec<i64>>,
        calls: AtomicUsize,
        defer_first: AtomicBool,
    }

    impl Seen {
        pub fn new() -> Arc<Self> {
            Arc::new(Self {
                handled: Mutex::new(Vec::new()),
                calls: AtomicUsize::new(0),
                defer_first: AtomicBool::new(false),
            })
        }
        /// The first call defers (`HandlerError::Defer`); later calls accept.
        pub fn deferring_once() -> Arc<Self> {
            let seen = Self::new();
            seen.defer_first.store(true, Ordering::SeqCst);
            seen
        }
        pub fn handled(&self) -> Vec<i64> {
            self.handled.lock().unwrap().clone()
        }
        pub fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl EventHandler for Seen {
        fn handle<'a>(
            &'a self,
            _cx: &'a HandlerCtx,
            event: &'a Event,
        ) -> BoxFuture<'a, Result<(), HandlerError>> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                if self.defer_first.swap(false, Ordering::SeqCst) {
                    return Err(HandlerError::Defer("not yet".into()));
                }
                self.handled.lock().unwrap().push(event.feed_seq);
                Ok(())
            })
        }
    }

    /// A consumer of `types` that blocks (rather than parks) on failure, so its runner does not
    /// replay dead letters at start (no statements besides steps).
    pub fn consumer(name: &'static str, types: &[&'static str], seen: &Arc<Seen>) -> ConsumerSpec {
        ConsumerSpec::new(name, EventFilter::Types(types.to_vec()), seen.clone())
            .on_failure(OnFailure::Block)
    }

    /// The registry of the `widgets` and `gadgets` fixtures with `consumers` and an optional gate.
    pub fn events_with(
        consumers: Vec<ConsumerSpec>,
        gate: Option<wrapt_events::ConsumerGate>,
    ) -> Events {
        let mut b = Events::builder()
            .module(ModuleEvents {
                schema: WIDGETS,
                module: "widgets",
                emitter: Emitter::Module,
                events: vec![EventSpec::new(WIDGET_CREATED).version::<WidgetCreated>(1)],
                describer: None,
            })
            .module(ModuleEvents {
                schema: GADGETS,
                module: "gadgets",
                emitter: Emitter::Module,
                events: vec![EventSpec::new(GADGET_UPDATED).version::<GadgetUpdatedV1>(1)],
                describer: None,
            });
        if let Some(gate) = gate {
            b = b.consumer_gate(gate);
        }
        for c in consumers {
            b = b.consumer(c);
        }
        b.build().unwrap()
    }

    pub async fn emit_widget(test: &TestDb, events: &Events) {
        let mut tx = Tx::begin(test.db(), WIDGETS, &ctx()).await.unwrap();
        events.emit(&mut tx, widget_draft()).await.unwrap();
        tx.commit().await.unwrap();
    }

    pub async fn emit_gadget(test: &TestDb, events: &Events) {
        let draft = wrapt_events::EventDraft::new(
            GADGET_UPDATED,
            subject(),
            &GadgetUpdatedV1 { title: "t".into() },
            wrapt_events::AclSnapshot::org(),
        )
        .unwrap();
        let mut tx = Tx::begin(test.db(), GADGETS, &ctx()).await.unwrap();
        events.emit(&mut tx, draft).await.unwrap();
        tx.commit().await.unwrap();
    }

    /// Publishes every pending row through the publisher (it notifies as it does in production)
    /// and returns the highest `feed_seq` given.
    pub async fn publish(test: &TestDb, events: &Events) -> i64 {
        let publisher = events.publisher(test.db().clone(), ctx());
        let mut max = 0;
        loop {
            let out = publisher.publish_batch().await.unwrap();
            match out.max_feed_seq {
                Some(seq) => max = max.max(seq),
                None => return max,
            }
        }
    }

    /// Numbers every pending row without any notification (as if the notification were lost or
    /// came from another binary); returns the highest `feed_seq` given.
    pub async fn number_silently(test: &TestDb) -> i64 {
        sqlx::query_scalar(
            "WITH n AS (UPDATE events.outbox o SET feed_seq = s.seq, published_at = now() \
             FROM (SELECT id, occurred_at, nextval('events.feed_seq') AS seq FROM events.outbox \
                   WHERE feed_seq IS NULL ORDER BY occurred_at, id) s \
             WHERE o.id = s.id AND o.occurred_at = s.occurred_at RETURNING o.feed_seq) \
             SELECT coalesce(max(feed_seq), 0) FROM n",
        )
        .fetch_one(test.admin())
        .await
        .unwrap()
    }

    pub async fn notify(test: &TestDb, channel: &str, payload: &str) {
        sqlx::query("SELECT pg_notify($1, $2)")
            .bind(channel)
            .bind(payload)
            .execute(test.admin())
            .await
            .unwrap();
    }

    /// The stored cursor, or `None` while the consumer has no row.
    pub async fn cursor(test: &TestDb, name: &str) -> Option<i64> {
        sqlx::query("SELECT last_feed_seq FROM events.consumer WHERE name = $1")
            .bind(name)
            .fetch_optional(test.admin())
            .await
            .unwrap()
            .map(|r| r.get(0))
    }

    pub async fn listener_backends(test: &TestDb) -> Vec<i32> {
        sqlx::query_scalar(
            "SELECT pid FROM pg_stat_activity \
             WHERE datname = current_database() AND application_name = $1 ORDER BY pid",
        )
        .bind(LISTENER_APPLICATION_NAME)
        .fetch_all(test.admin())
        .await
        .unwrap()
    }

    /// Polls `check` every 20 ms for up to 30 s (a liveness wait, not a latency gate).
    pub async fn eventually<F, Fut>(what: &str, mut check: F)
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = bool>,
    {
        for _ in 0..1_500 {
            if check().await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("timed out waiting for: {what}");
    }

    /// How many statements of `statements` are consumer scans (the batch statement of a step).
    pub fn scans(statements: &[String]) -> usize {
        statements
            .iter()
            .filter(|s| s.contains("AS head FROM events.outbox"))
            .count()
    }

    async fn stop_signal(mut rx: watch::Receiver<bool>) {
        let _ = rx.wait_for(|stop| *stop).await;
    }

    /// A listener and runners in typed mode on the current runtime.
    pub struct Wired {
        pub wakes: ConsumerWakes,
        stop: watch::Sender<bool>,
        tasks: Vec<JoinHandle<()>>,
    }

    impl Wired {
        pub fn new() -> Self {
            Self {
                wakes: ConsumerWakes::new(),
                stop: watch::channel(false).0,
                tasks: Vec::new(),
            }
        }

        /// Gives the registry the job wakes (before the listener starts).
        pub fn with_jobs(&mut self, jobs: wrapt_jobs::JobWakes) {
            self.wakes = self.wakes.clone().with_jobs(jobs);
        }

        pub fn listener(&mut self, test: &TestDb) {
            let (_head, task) = FeedListener::spawn_with_wakes(
                test.db(),
                ctx(),
                self.wakes.clone(),
                stop_signal(self.stop.subscribe()),
            );
            self.tasks.push(task);
        }

        pub fn runner(&mut self, test: &TestDb, events: &Events, name: &str, fallback: Duration) {
            let runner = events
                .consumer_runner(name, test.db().clone(), ctx())
                .unwrap()
                .with_wakes(&self.wakes)
                .with_fallback_poll(fallback);
            let stop = stop_signal(self.stop.subscribe());
            self.tasks.push(tokio::spawn(async move {
                runner.run(stop).await.unwrap();
            }));
        }

        /// Waits until the listener holds its connection, every consumer in `names` has a cursor
        /// row (`names` empty: no wait), and the start-up wakes have settled.
        pub async fn settle(&self, test: &TestDb, names: &[&str]) {
            eventually("the listener connection", || async {
                listener_backends(test).await.len() == 1
            })
            .await;
            for name in names {
                eventually("a cursor row", || async {
                    cursor(test, name).await.is_some()
                })
                .await;
            }
            tokio::time::sleep(Duration::from_millis(700)).await;
        }

        pub async fn stop(self) {
            self.stop.send(true).unwrap();
            for task in self.tasks {
                timeout(Duration::from_secs(30), task)
                    .await
                    .expect("the task stops")
                    .unwrap();
            }
        }
    }
}
