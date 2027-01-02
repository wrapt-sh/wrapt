//! A server that installs the plugin of these tests from a package and runs its program. What is
//! special about the plugin is in [`plugin`], and the script that starts its program in the tests
//! comes from whoever uses this.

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
use wrapt_core::time::ManualClock;
use wrapt_db::Tx;
use wrapt_jobs::{JobDraft, JobWakes};
use wrapt_plugins::Programs;
use wrapt_search::QueueRunner;
use wrapt_testkit::TestDb;

use crate::market::IndexOpts;
use crate::packages::{Packages, Version};
use crate::plugin;
use crate::support::integrations::{Session, session};
use crate::support::{self, MAYA, TestApp, body_json, send};

/// "COUNT": one installation at a time, because the roles of the plugins belong to the whole
/// database server.
const TURN: i64 = 0x0043_4f55_4e54;
const PATIENCE: Duration = Duration::from_secs(60);
/// The marketplace that Wrapt brings along. Only from there comes a plugin of ours.
pub const OFFICIAL: &str = "wrapt-official";
/// What these marketplaces offer, by the database of the server.
static SHOPS: Mutex<BTreeMap<String, Packages>> = Mutex::new(BTreeMap::new());

/// The plugin in a server.
pub struct Installed {
    folder: PathBuf,
    stop: CancellationToken,
}

impl Drop for Installed {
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
    let room = "SELECT NOT EXISTS (SELECT 1 FROM pg_namespace WHERE nspname = $1)";
    let room: bool = sqlx::query_scalar(room)
        .bind(plugin::ID)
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
    let log = format!("store/programs/{}/program.log", plugin::ID);
    std::fs::read_to_string(folder.join(log)).unwrap_or_default()
}

/// The first part of the names of everything the plugin has.
fn names() -> String {
    format!("{}.", plugin::ID)
}

/// Whether `sql` gives true. `$1` is the first part of the plugin's names.
async fn truth(t: &TestApp, sql: &'static str) -> bool {
    sqlx::query_scalar(sql)
        .bind(names())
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

impl Installed {
    /// Makes the plugin ready in the server `t`, which knows its people already. `script` says how
    /// its program starts, with the file that has the time when the test has its own, and `manifest`
    /// changes what the package says.
    pub async fn start(
        t: &TestApp,
        follow: fn(&ManualClock, &Path),
        script: fn(Option<&Path>) -> String,
        manifest: fn(&mut Value),
    ) -> Self {
        let p = &t.app.platform;
        p.settings.load().await.unwrap();
        // As a server does it when it starts.
        let cx = Ctx::system("composed.start", t.clock.clone());
        p.graph.sync_registry(&p.db, &cx).await.unwrap();
        let folder = folder(&t.test);
        std::fs::create_dir_all(&folder).unwrap();
        // A server that uses a real store has the real time, and so has its program.
        let follows = std::ptr::addr_eq(Arc::as_ptr(&p.clock), Arc::as_ptr(&t.clock));
        let clock = follows.then(|| folder.join("clock"));
        if let Some(clock) = &clock {
            follow(&t.clock, clock);
        }

        let script = script(clock.as_deref());
        let shop = SHOPS.lock().unwrap().remove(t.test.name());
        let mut shop = shop.expect("a database of these tests");
        let entry = shop.pack(&Version {
            script: Some(&script),
            manifest,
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
        let installed = Self { folder, stop };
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
        installed
    }

    /// The API with the routes of the plugin.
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
            let cx = Ctx::system("composed.search", t.clock.clone());
            QueueRunner::new(
                p.search_providers.clone(),
                p.db.clone(),
                cx,
                JobWakes::new(),
            )
            .run_once()
            .await
            .unwrap();
            let quiet = "SELECT $1 <> '' AND NOT EXISTS \
                           (SELECT 1 FROM events.outbox WHERE feed_seq IS NULL) \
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
             FROM events.consumer WHERE starts_with(name, $2)",
        )
        .bind(wrapt_events::WAKE_CHANNEL)
        .bind(names())
        .execute(t.test.admin())
        .await
        .unwrap();
        until(
            t,
            "the program reads every event",
            "SELECT NOT EXISTS (SELECT 1 FROM events.consumer \
             WHERE starts_with(name, $1) AND state = 'active' AND last_feed_seq \
               < (SELECT coalesce(max(feed_seq), 0) FROM events.outbox))",
        )
        .await;
        let trouble: Vec<(String, String)> = sqlx::query_as(
            "SELECT consumer, error FROM events.dead_letter \
             WHERE starts_with(consumer, $1) AND resolved_at IS NULL \
             UNION ALL SELECT name, coalesce(last_error, '') FROM events.consumer \
             WHERE starts_with(name, $1) AND state <> 'active'",
        )
        .bind(names())
        .fetch_all(t.test.admin())
        .await
        .unwrap();
        assert!(trouble.is_empty(), "{trouble:?}\n{}", log(t));
    }

    /// These consumers of the plugin read every event again.
    pub async fn replay(&self, t: &TestApp, consumers: &[&str]) {
        let cx = Ctx::system("composed.replay", t.clock.clone());
        for name in consumers {
            let again = wrapt_events::consumers::reset_cursor(t.test.db(), &cx, name, 0).await;
            again.unwrap();
        }
        self.reads(t).await;
    }

    /// Runs one job of the kind now.
    pub async fn run_job(&self, t: &TestApp, kind: &str) {
        let cx = Ctx::system("composed.jobs", t.clock.clone());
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
             WHERE starts_with(kind, $1) AND state IN ('available', 'running'))",
        )
        .await;
        let left: Vec<(String, String)> = sqlx::query_as(
            "SELECT kind, state FROM jobs.job \
             WHERE starts_with(kind, $1) AND state <> 'completed'",
        )
        .bind(names())
        .fetch_all(t.test.admin())
        .await
        .unwrap();
        assert!(left.is_empty(), "{left:?}\n{}", log(t));
    }

    /// The program knows the settings as they are now.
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
