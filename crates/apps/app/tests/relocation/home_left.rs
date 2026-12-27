//! OV4g3 T3/T4: a move names the home
//! reservations it leaves in the manifest, and the new Wrapt clears exactly those once it has
//! committed. Every wait is a bounded loop; nothing asserts a duration.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::http::StatusCode;
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_app::relocation::left_homes;
use wrapt_app::supervise::{Task, supervise};
use wrapt_relocation_api::LeftHomeV1;
use wrapt_runner_pairing::MachineKey;

use crate::follow::{borrowed, source_settings};
use crate::fx::World;
use crate::mv::{Dst, pg_bin, source};
use crate::paired_driver::insert_row;
use crate::rig::Rig;
use crate::support::{MAYA, body_json, send};

const RECONNECT: &str = "/api/v1/admin/move/reconnect";

/// A confirmed pairing on `w`: its id and its profile's name.
async fn pair_box(w: &World, name: &str) -> (Uuid, String) {
    let key = MachineKey::generate().unwrap();
    let id = crate::paired_home::pair(w, name, &key, "127.0.0.1:9".parse().unwrap()).await;
    let profile: String =
        sqlx::query_scalar("SELECT profile FROM threads.runner_pairing WHERE id = $1")
            .bind(id)
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    (id, profile)
}

/// What the install grant writes under the pairing's lock: the machine is reserved for `server`.
async fn reserve(db: &PgPool, pairing: Uuid, server: Uuid) {
    sqlx::query(
        "UPDATE threads.runner_pairing SET home_reserved_at = now(), home_server = $2
          WHERE id = $1",
    )
    .bind(pairing)
    .bind(server)
    .execute(db)
    .await
    .unwrap();
}

async fn reservation_of(db: &PgPool, pairing: Uuid) -> Option<Uuid> {
    sqlx::query_scalar("SELECT home_server FROM threads.runner_pairing WHERE id = $1")
        .bind(pairing)
        .fetch_one(db)
        .await
        .unwrap()
}

async fn set_attempt(w: &World, attempt: Uuid, via: Option<&str>, server: Option<Uuid>) {
    sqlx::query("UPDATE relocation.attempt SET via = $2, server_id = $3 WHERE id = $1")
        .bind(attempt)
        .bind(via)
        .bind(server)
        .execute(w.t.test.admin())
        .await
        .unwrap();
}

/// The `left_homes` of the bundle the frozen source writes for `attempt`, sorted.
async fn exported(w: &World, attempt: Uuid) -> Option<Vec<LeftHomeV1>> {
    w.freeze(attempt).await;
    let bundle = w.t.app.export_move_bundle(attempt).await.unwrap();
    bundle.manifest.left_homes.map(|mut homes| {
        homes.sort_by_key(|h| h.pairing);
        homes
    })
}

fn sorted(mut homes: Vec<LeftHomeV1>) -> Option<Vec<LeftHomeV1>> {
    homes.sort_by_key(|h| h.pairing);
    Some(homes)
}

fn home(pairing: Uuid, server: Uuid) -> LeftHomeV1 {
    LeftHomeV1 { pairing, server }
}

// ------------------------------------------------------------------ T3: the export

#[tokio::test]
async fn a_paired_move_lists_the_inherited_and_the_stale_reservation_and_not_its_own() {
    let Some(bin) = pg_bin() else { return };
    let settings = source_settings();
    let (w, attempt) = source(&bin, &borrowed(&settings)).await;
    let db = w.t.test.admin();
    // The source's own home, inherited from the instance that promoted it: no server row here.
    let (inherited, _) = pair_box(&w, "box-inherited").await;
    let inherited_server = Uuid::now_v7();
    reserve(db, inherited, inherited_server).await;
    // A paired row of this source that failed with its removal unreached: the reservation stays.
    let (stale, _) = pair_box(&w, "box-stale").await;
    let stale_server = insert_row(&w, stale, "wsetup_fictional-code-1").await;
    sqlx::query("UPDATE relocation.server SET state = 'failed' WHERE id = $1")
        .bind(stale_server)
        .execute(db)
        .await
        .unwrap();
    reserve(db, stale, stale_server).await;
    // The machine this move installs Wrapt on.
    let (current, _) = pair_box(&w, "box-current").await;
    let current_server = insert_row(&w, current, "wsetup_fictional-code-2").await;
    reserve(db, current, current_server).await;
    set_attempt(&w, attempt, Some("link"), Some(current_server)).await;

    let left = exported(&w, attempt).await;
    assert_eq!(
        left,
        sorted(vec![
            home(inherited, inherited_server),
            home(stale, stale_server)
        ])
    );
}

#[tokio::test]
async fn a_move_that_is_not_paired_lists_every_reservation() {
    let Some(bin) = pg_bin() else { return };
    let settings = source_settings();
    let (w, attempt) = source(&bin, &borrowed(&settings)).await;
    let db = w.t.test.admin();
    let (a, _) = pair_box(&w, "box-a").await;
    let (b, _) = pair_box(&w, "box-b").await;
    let (a_server, b_server) = (Uuid::now_v7(), Uuid::now_v7());
    reserve(db, a, a_server).await;
    reserve(db, b, b_server).await;
    let left = exported(&w, attempt).await;
    assert_eq!(left, sorted(vec![home(a, a_server), home(b, b_server)]));
}

#[tokio::test]
async fn a_link_move_whose_server_has_no_reservation_lists_nothing_at_all() {
    // The safety net: a missing fact never makes the new Wrapt clear its own home.
    let Some(bin) = pg_bin() else { return };
    let settings = source_settings();
    let (w, attempt) = source(&bin, &borrowed(&settings)).await;
    let (other, _) = pair_box(&w, "box-other").await;
    reserve(w.t.test.admin(), other, Uuid::now_v7()).await;
    set_attempt(&w, attempt, Some("link"), Some(Uuid::now_v7())).await;
    assert_eq!(exported(&w, attempt).await, None);
}

#[tokio::test]
async fn a_source_without_a_reservation_lists_an_empty_set() {
    let Some(bin) = pg_bin() else { return };
    let settings = source_settings();
    let (w, attempt) = source(&bin, &borrowed(&settings)).await;
    pair_box(&w, "box-free").await;
    assert_eq!(exported(&w, attempt).await, Some(vec![]));
}

// ------------------------------------------------------------------ T4: the target

type Machine = (Uuid, String, Uuid);

/// The machine Wrapt left, the machine the new Wrapt is installed on, and the move.
struct Homes {
    rig: Rig,
    left: Machine,
    own: Machine,
}

/// A source with an inherited reservation and the target's own (the attempt's server), moved to
/// a real target that holds the copy `ready`, not committed.
async fn ready_move(bin: &str) -> Homes {
    let settings = source_settings();
    let dst = Dst::new(bin, &[]).await;
    let rig = Rig::over(bin, &borrowed(&settings), dst).await;
    let db = rig.w.t.test.admin();
    let (left_pairing, left_profile) = pair_box(&rig.w, "box-left").await;
    let left_server = Uuid::now_v7();
    reserve(db, left_pairing, left_server).await;
    let (own_pairing, own_profile) = pair_box(&rig.w, "box-own").await;
    let own_server = Uuid::now_v7();
    reserve(db, own_pairing, own_server).await;

    rig.connect().await;
    set_attempt(&rig.w, rig.attempt_id().await, None, Some(own_server)).await;
    let (status, started) = rig.post("/api/v1/admin/move:start", None).await;
    assert_eq!(status, StatusCode::OK, "{started}");
    let ready = rig.until(&["ready", "failed"]).await;
    assert_eq!(ready["attempt"]["state"], "ready", "{ready}");
    assert_eq!(rig.dst.receive().await.0, "ready");
    Homes {
        rig,
        left: (left_pairing, left_profile, left_server),
        own: (own_pairing, own_profile, own_server),
    }
}

impl Homes {
    fn target_db(&self) -> &PgPool {
        self.rig.dst.t.test.admin()
    }

    async fn commit(&mut self) {
        self.rig.switch(true).await;
        assert_eq!(self.rig.dst.receive().await.0, "committed");
        self.rig.dst.restart_after_move().await;
    }

    async fn release(&self) -> u32 {
        self.rig
            .dst
            .t
            .app
            .platform
            .release_left_homes()
            .await
            .unwrap()
    }

    async fn audited(&self) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM audit.entry WHERE action = 'threads.runner_home_left'",
        )
        .fetch_one(self.target_db())
        .await
        .unwrap()
    }
}

/// Maya, signed in at the target, with the target's HTTP stack.
struct MayaAt {
    maya: crate::fx::Browser,
    http: wrapt_http::HttpApp,
}

impl MayaAt {
    async fn at(rig: &Rig) -> Self {
        let http = rig.dst.wire.0.lock().unwrap().clone();
        let maya = crate::fx::browser(&rig.dst.t, &http, MAYA).await;
        Self { maya, http }
    }

    async fn call(&self, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let response = send(&self.http, self.maya.req(method, path, body), None).await;
        let status = response.status();
        (status, body_json(response).await)
    }

    async fn unpair(&self, profile: &str) -> (StatusCode, Value) {
        self.call(
            "POST",
            &format!("/api/v1/admin/runners/{profile}:unpair"),
            Some(json!({})),
        )
        .await
    }

    async fn this_machine(&self, runner: &str) -> bool {
        let (status, list) = self.call("GET", RECONNECT, None).await;
        assert_eq!(status, StatusCode::OK, "{list}");
        list["runners"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["name"] == runner)
            .unwrap_or_else(|| panic!("{runner} is not in {list}"))["this_machine"]
            .as_bool()
            .unwrap()
    }
}

#[tokio::test]
async fn the_committed_copy_clears_the_machine_the_source_left_and_keeps_its_own() {
    let Some(bin) = pg_bin() else { return };
    let mut m = Box::pin(ready_move(&bin)).await;
    let (left, left_profile, left_server) = m.left.clone();
    let (own, own_profile, own_server) = m.own.clone();

    // The manifest names the left machine and not the target's own.
    let listed: Value = sqlx::query_scalar("SELECT manifest->'left_homes' FROM relocation.receive")
        .fetch_one(m.target_db())
        .await
        .unwrap();
    assert_eq!(
        listed,
        json!([{"pairing": left, "server": left_server}]),
        "{listed}"
    );
    // Restored but not committed: both reservations are there and nothing is cleared.
    assert_eq!(reservation_of(m.target_db(), left).await, Some(left_server));
    assert_eq!(reservation_of(m.target_db(), own).await, Some(own_server));
    assert_eq!(m.release().await, 0, "a ready copy clears nothing");
    assert_eq!(reservation_of(m.target_db(), left).await, Some(left_server));

    m.commit().await;
    // The commit alone clears nothing: the copy still refuses to unpair the left machine.
    let maya = MayaAt::at(&m.rig).await;
    assert_eq!(reservation_of(m.target_db(), left).await, Some(left_server));
    let (status, refused) = maya.unpair(&left_profile).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert!(
        refused.to_string().contains("runner_server_home"),
        "{refused}"
    );
    assert!(maya.this_machine(&left_profile).await);
    assert!(maya.this_machine(&own_profile).await);

    assert_eq!(m.release().await, 1);
    assert_eq!(reservation_of(m.target_db(), left).await, None);
    assert_eq!(reservation_of(m.target_db(), own).await, Some(own_server));
    assert!(!maya.this_machine(&left_profile).await);
    assert!(maya.this_machine(&own_profile).await);
    assert_eq!(m.audited().await, 1);
    // The left machine can be unpaired now.
    let (status, unpaired) = maya.unpair(&left_profile).await;
    assert_eq!(status, StatusCode::OK, "{unpaired}");
    // A second run changes and audits nothing.
    assert_eq!(m.release().await, 0);
    assert_eq!(m.audited().await, 1);
    // A reservation made afterwards for a new server survives another run.
    let newer = Uuid::now_v7();
    reserve(m.target_db(), left, newer).await;
    assert_eq!(m.release().await, 0);
    assert_eq!(reservation_of(m.target_db(), left).await, Some(newer));
    // The source's own reservations are what they were.
    let source_db = m.rig.w.t.test.admin();
    assert_eq!(reservation_of(source_db, left).await, Some(left_server));
    assert_eq!(reservation_of(source_db, own).await, Some(own_server));
}

#[tokio::test]
async fn a_manifest_without_the_list_clears_nothing() {
    // A source that predates the list: the copy cannot tell its own home from the left one.
    let Some(bin) = pg_bin() else { return };
    let mut m = Box::pin(ready_move(&bin)).await;
    sqlx::query("UPDATE relocation.receive SET manifest = manifest - 'left_homes'")
        .execute(m.target_db())
        .await
        .unwrap();
    m.commit().await;
    assert_eq!(m.release().await, 0);
    assert_eq!(
        reservation_of(m.target_db(), m.left.0).await,
        Some(m.left.2)
    );
    assert_eq!(reservation_of(m.target_db(), m.own.0).await, Some(m.own.2));
    assert_eq!(m.audited().await, 0);
}

// ------------------------------------------------------------------ T4: under the supervisor

/// Runs `left_homes::task` of `platform` beside a sibling that only waits for its token, and
/// returns once `settled` held (the release happened or there was nothing to do): the supervisor
/// is still running and the sibling was not told to stop. Then the root token is cancelled and
/// the supervisor must return `Ok`.
async fn supervised(platform: &wrapt_app::Platform, settled: impl AsyncFn() -> bool) {
    let root = CancellationToken::new();
    let stopped = Arc::new(AtomicBool::new(false));
    let sibling = {
        let stopped = stopped.clone();
        Task::new("sibling", move |token: CancellationToken| async move {
            token.cancelled().await;
            stopped.store(true, Ordering::SeqCst);
            Ok::<(), std::convert::Infallible>(())
        })
    };
    let running = tokio::spawn(supervise(
        root.clone(),
        Duration::from_secs(10),
        vec![left_homes::task(platform), sibling],
    ));
    let mut done = false;
    for _ in 0..200 {
        if settled().await {
            done = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(done, "the release never happened");
    // Give a task that wrongly returns a moment to be noticed by the supervisor.
    for _ in 0..20 {
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(!running.is_finished(), "the supervisor stopped on its own");
        assert!(!stopped.load(Ordering::SeqCst), "a sibling was stopped");
    }
    root.cancel();
    let ended = tokio::time::timeout(Duration::from_secs(20), running)
        .await
        .expect("the supervisor returns after the cancellation")
        .unwrap();
    assert!(ended.is_ok(), "{ended:?}");
    assert!(stopped.load(Ordering::SeqCst));
}

#[tokio::test]
async fn the_task_keeps_the_supervisor_and_its_siblings_running_until_cancelled() {
    let Some(bin) = pg_bin() else { return };
    let mut m = Box::pin(ready_move(&bin)).await;
    // Not committed: nothing to clear.
    supervised(&m.rig.dst.t.app.platform, async || true).await;
    m.commit().await;
    let (left, _, left_server) = m.left.clone();
    assert_eq!(reservation_of(m.target_db(), left).await, Some(left_server));
    // With a clear: the task releases the left home and then waits for the token.
    let db = m.target_db().clone();
    supervised(&m.rig.dst.t.app.platform, async || {
        reservation_of(&db, left).await.is_none()
    })
    .await;
    assert_eq!(m.audited().await, 1);
    // Again with nothing left to clear.
    supervised(&m.rig.dst.t.app.platform, async || true).await;
    assert_eq!(m.audited().await, 1);
    assert_eq!(
        reservation_of(m.target_db(), m.own.0).await,
        Some(m.own.2),
        "the target's own home stays"
    );
}
