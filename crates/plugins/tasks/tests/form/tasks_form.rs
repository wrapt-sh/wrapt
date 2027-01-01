//! The form in which these tests meet Tasks: here the server installs it from a package and runs
//! its program. The same module in the tests of `wrapt-app` has Tasks compiled in.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use sqlx::{Connection as _, PgConnection};
use tokio_util::sync::CancellationToken;
use wrapt_app::OfficialMarketplace;
use wrapt_core::Ctx;
use wrapt_core::remote::{Call, Carried, Carrier};
use wrapt_db::Tx;
use wrapt_jobs::{JobDraft, JobWakes};
use wrapt_plugins::{PluginCarrier, Programs};
use wrapt_search::QueueRunner;
use wrapt_tasks_api::{RemoteTasksService, TasksService};
use wrapt_testkit::TestDb;

use crate::market::IndexOpts;
use crate::packages::{Packages, Version};
use crate::support::integrations::{Session, session};
use crate::support::{self, MAYA, TestApp, body_json, send};
use crate::{plugin, program};

/// "COUNT": one installation at a time, because the roles of the plugins belong to the whole
/// database server.
const TURN: i64 = 0x0043_4f55_4e54;
const PATIENCE: Duration = Duration::from_secs(60);
/// The marketplace that Wrapt brings along. Only from there comes a plugin of ours.
pub const OFFICIAL: &str = "wrapt-official";
/// What these marketplaces offer, by the database of the server.
static SHOPS: Mutex<BTreeMap<String, Packages>> = Mutex::new(BTreeMap::new());

/// Whether the server has the plugin Notes.
pub const HAS_NOTES: bool = false;

pub struct Tasks {
    folder: PathBuf,
    stop: CancellationToken,
}

impl Drop for Tasks {
    fn drop(&mut self) {
        self.stop.cancel();
        if std::thread::panicking() {
            println!("the program wrote:\n{}", log_in(&self.folder));
        }
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

/// What a test has on disk.
fn folder(test: &TestDb) -> PathBuf {
    Path::new(plugin::SCRATCH).join(test.name())
}

/// A database for a server without plugins, which may take packages from this computer and has the
/// keys of the official marketplace, as a release has.
pub async fn database() -> TestDb {
    let test = TestDb::new().await.unwrap();
    let room = "SELECT NOT EXISTS (SELECT 1 FROM pg_namespace WHERE nspname = 'tasks')";
    let room: bool = sqlx::query_scalar(room)
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert!(room, "these tests run with WRAPT_TEST_CORE_ONLY=1");
    for (key, value) in [
        ("plugins.allow_local_sources", json!(true)),
        ("plugins.store_dir", json!(folder(&test).join("store"))),
    ] {
        sqlx::query(
            "INSERT INTO settings.value (key, value, version, updated_by, updated_at) \
             VALUES ($1, $2, 1, $3, now())",
        )
        .bind(key)
        .bind(value)
        .bind(json!({"type": "user", "user_id": MAYA}))
        .execute(test.admin())
        .await
        .unwrap();
    }
    let shop = Packages::new();
    let (key, other) = (&shop.market.key, &shop.market.other_key);
    let official = OfficialMarketplace {
        id: OFFICIAL.to_owned(),
        name: "Wrapt".to_owned(),
        url: shop.market.market_url(),
        keys: vec![key.public.clone(), other.public.clone()],
        checkpoint: None,
    };
    let name = || test.name().to_owned();
    support::OFFICIAL.lock().unwrap().insert(name(), official);
    SHOPS.lock().unwrap().insert(name(), shop);
    test
}

/// The contract with every method, under the name that the client does not know.
struct Whole(PluginCarrier);

impl Carrier for Whole {
    fn carry<'a>(&'a self, call: Call<'a>) -> Carried<'a> {
        let contract = program::WHOLE;
        self.0.carry(Call { contract, ..call })
    }
}

/// The administrator's requests to the server.
struct Admin<'a> {
    t: &'a TestApp,
    app: wrapt_http::HttpApp,
    session: Session,
}

impl Admin<'_> {
    async fn post(&self, path: &str, body: Value) -> Value {
        let request = Request::post(format!("/api/v1{path}"))
            .header(header::COOKIE, &self.session.cookie)
            .header(header::ORIGIN, support::APP_ORIGIN)
            .header("x-csrf-token", &self.session.csrf)
            .header("idempotency-key", uuid::Uuid::now_v7().to_string())
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let answer = send(&self.app, request, None).await;
        let status = answer.status();
        let answer = body_json(answer).await;
        let log = log(self.t);
        assert!(status.is_success(), "POST {path}: {status} {answer}\n{log}");
        answer
    }
}

fn programs(t: &TestApp) -> &Programs {
    t.app.platform.plugins.process_plugins().unwrap()
}

/// What the program wrote.
fn log(t: &TestApp) -> String {
    log_in(&folder(&t.test))
}

fn log_in(folder: &Path) -> String {
    std::fs::read_to_string(folder.join("store/programs/tasks/program.log")).unwrap_or_default()
}

async fn truth(t: &TestApp, sql: &'static str) -> bool {
    sqlx::query_scalar(sql)
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

/// Waits until `sql` gives true.
async fn until(t: &TestApp, what: &str, sql: &'static str) {
    let started = Instant::now();
    while !truth(t, sql).await {
        assert!(
            started.elapsed() < PATIENCE,
            "{what}: not within {PATIENCE:?}\n{}",
            log(t)
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

impl Tasks {
    /// Makes Tasks ready in the server `t`, which knows its people already.
    pub async fn start(t: &TestApp) -> Self {
        let p = &t.app.platform;
        p.settings.load().await.unwrap();
        // As a server does it when it starts.
        let cx = Ctx::system("tasks.composed.start", t.clock.clone());
        p.graph.sync_registry(&p.db, &cx).await.unwrap();
        let folder = folder(&t.test);
        std::fs::create_dir_all(&folder).unwrap();
        // A server that uses a real store has the real time, and so has its program.
        let follows = std::ptr::addr_eq(Arc::as_ptr(&p.clock), Arc::as_ptr(&t.clock));
        let clock = follows.then(|| folder.join("clock"));
        if let Some(clock) = &clock {
            program::follow(&t.clock, clock);
        }

        let script = program::script(clock.as_deref());
        let shop = SHOPS.lock().unwrap().remove(t.test.name());
        let mut shop = shop.expect("a database of these tests");
        let entry = shop.pack(&Version {
            script: Some(&script),
            manifest: |m| {
                m["provides"]["contracts"][program::WHOLE] = json!(1);
            },
            ..Version::default()
        });
        shop.entries.push(entry);
        // Its keys are in the server, so the index lists none.
        shop.publish_index(&IndexOpts {
            listed_keys: Vec::new(),
            ..IndexOpts::signed(OFFICIAL, &shop.market.key)
        });

        let stop = CancellationToken::new();
        tokio::spawn({
            let (programs, stop) = (programs(t).clone(), stop.clone());
            async move { programs.run(stop).await }
        });
        let tasks = Self { folder, stop };
        let mut turn = PgConnection::connect_with(&t.test.connect_options().database("postgres"))
            .await
            .unwrap();
        sqlx::query("SELECT pg_advisory_lock($1)")
            .bind(TURN)
            .execute(&mut turn)
            .await
            .unwrap();
        install(t).await;
        turn.close().await.unwrap();
        tasks
    }

    /// The service, as the rest of the server calls it, but with every method.
    pub fn service(&self, t: &TestApp) -> Arc<dyn TasksService> {
        let carrier = Whole(t.app.platform.plugins.carrier(1));
        Arc::new(RemoteTasksService::new(Arc::new(carrier)))
    }

    /// The API with the routes of Tasks.
    pub fn document(&self, t: &TestApp) -> Value {
        let mut all = serde_json::to_value(wrapt_app::http::document(&t.app).unwrap()).unwrap();
        for offer in programs(t).offers().iter() {
            let theirs = &offer.describe.openapi;
            let paths = all["paths"].as_object_mut().unwrap();
            paths.extend(theirs["paths"].as_object().unwrap().clone());
            for (kind, parts) in theirs["components"].as_object().unwrap() {
                if let Some(known) = all["components"][kind].as_object_mut() {
                    known.extend(parts.as_object().unwrap().clone());
                }
            }
        }
        all
    }

    /// Everybody has read every event, and nobody had a problem with one.
    pub async fn drain(&self, t: &TestApp) {
        loop {
            let report = wrapt_testkit::events::drain(&t.app.platform.events, &t.app.platform.db);
            let report = report.await.unwrap();
            assert!(
                report.blocked.is_empty() && report.parked.values().all(|n| *n == 0),
                "{report:?}"
            );
            self.reads(t).await;
            // The search has asked the program about every record that is different now.
            let p = &t.app.platform;
            let cx = Ctx::system("tasks.composed.search", t.clock.clone());
            QueueRunner::new(
                p.search_providers.clone(),
                p.db.clone(),
                cx,
                JobWakes::new(),
            )
            .run_once()
            .await
            .unwrap();
            let quiet = "SELECT NOT EXISTS (SELECT 1 FROM events.outbox WHERE feed_seq IS NULL) \
                         AND NOT EXISTS (SELECT 1 FROM search.queue)";
            if truth(t, quiet).await {
                return;
            }
        }
    }

    /// The program reads every event there is.
    async fn reads(&self, t: &TestApp) {
        sqlx::query(
            "SELECT pg_notify($1, jsonb_build_object('consumers', jsonb_agg(name))::text) \
             FROM events.consumer WHERE starts_with(name, 'tasks.')",
        )
        .bind(wrapt_events::WAKE_CHANNEL)
        .execute(t.test.admin())
        .await
        .unwrap();
        until(
            t,
            "the program reads every event",
            "SELECT NOT EXISTS (SELECT 1 FROM events.consumer \
             WHERE starts_with(name, 'tasks.') AND state = 'active' AND last_feed_seq \
               < (SELECT coalesce(max(feed_seq), 0) FROM events.outbox))",
        )
        .await;
        let trouble: Vec<(String, String)> = sqlx::query_as(
            "SELECT consumer, error FROM events.dead_letter \
             WHERE starts_with(consumer, 'tasks.') AND resolved_at IS NULL \
             UNION ALL SELECT name, coalesce(last_error, '') FROM events.consumer \
             WHERE starts_with(name, 'tasks.') AND state <> 'active'",
        )
        .fetch_all(t.test.admin())
        .await
        .unwrap();
        assert!(trouble.is_empty(), "{trouble:?}\n{}", log(t));
    }

    /// The consumer reads every event again. The items of the Inbox come from two consumers of the
    /// plugin.
    pub async fn replay(&self, t: &TestApp, consumer: &str) {
        let p = &t.app.platform;
        self.drain(t).await;
        let theirs: &[&str] = if consumer == "inbox.items" {
            let report = wrapt_testkit::events::replay(&p.events, &p.db, consumer);
            let report = report.await.unwrap();
            assert!(report.parked.values().all(|n| *n == 0), "{report:?}");
            &["tasks.inbox", "tasks.inbox_of_others"]
        } else {
            &[consumer]
        };
        let cx = Ctx::system("tasks.composed.replay", t.clock.clone());
        for name in theirs {
            let again = wrapt_events::consumers::reset_cursor(t.test.db(), &cx, name, 0).await;
            again.unwrap();
        }
        self.reads(t).await;
    }

    /// Runs one job of the kind now.
    pub async fn run_job(&self, t: &TestApp, kind: &str) {
        let cx = Ctx::system("tasks.composed.jobs", t.clock.clone());
        let mut tx = Tx::begin(&t.app.platform.db, wrapt_plugins::SCHEMA, &cx)
            .await
            .unwrap();
        let job = JobDraft::new(kind, &json!({}));
        t.app.jobs.enqueue(&mut tx, job).await.unwrap();
        tx.commit().await.unwrap();
        until(
            t,
            "the job has run",
            "SELECT NOT EXISTS (SELECT 1 FROM jobs.job \
             WHERE starts_with(kind, 'tasks.') AND state IN ('available', 'running'))",
        )
        .await;
        let left: Vec<(String, String)> = sqlx::query_as(
            "SELECT kind, state FROM jobs.job \
             WHERE starts_with(kind, 'tasks.') AND state <> 'completed'",
        )
        .fetch_all(t.test.admin())
        .await
        .unwrap();
        assert!(left.is_empty(), "{left:?}\n{}", log(t));
    }

    /// Tasks knows the settings as they are now.
    pub async fn knows_the_settings(&self, t: &TestApp) {
        t.app.platform.settings.load().await.unwrap();
        programs(t).deliver_now().await;
    }
}

/// As an administrator does it.
async fn install(t: &TestApp) {
    let app = support::http_app(t);
    let session = session(t, &app, MAYA).await;
    let admin = Admin { t, app, session };
    admin
        .post(&format!("/marketplaces/{OFFICIAL}:refresh"), json!({}))
        .await;
    let mut wish = json!({"marketplace": OFFICIAL, "id": plugin::ID, "version": plugin::VERSION});
    let plan = admin.post("/plugins:plan", wish.clone()).await;
    wish["approve"] = plan["plan_digest"].clone();
    admin.post("/plugins:install", wish).await;
}
