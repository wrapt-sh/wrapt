//! The fixture of the source pipeline's tests (OV4f Group E): a source world whose move seams are
//! real (the way to the target is the target's own HTTP stack, with a switch that makes the target
//! unreachable and a counter of what was sent), a target whose restore is the real pipeline, and
//! helpers to drive the move through the admin routes.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use axum::http::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_app::relocation::MoveHooks;
use wrapt_app::relocation::source::SourceTuning;
use wrapt_relocation::client::{
    ClientError, Retry, Transport, TransportFactory, WireRequest, WireResponse,
};
use wrapt_relocation::moved::MovedTuning;

use crate::fx::World;
use crate::mv::{Dst, PFX};
use crate::support::{TOM, body_json, send};
use crate::tgt::{AppWire, Restarts};

/// A future that need not be `Send` (the app's registrations are not), boxed so that the big
/// setup does not sit in every test's own future.
pub type LocalFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + 'a>>;

/// What the target's wire does to a request: nothing, refuse to answer, or answer after the
/// target applied it with the answer lost.
#[derive(Default)]
pub struct Faults {
    /// Every request fails with a transport error.
    pub down: AtomicBool,
    /// How many of the next requests are applied by the target but their answer is lost.
    pub lose_answers: AtomicUsize,
    /// Requests that reached the wire (answered or not).
    pub sent: AtomicUsize,
    /// A path fragment that, when it appears in a request, takes the target down for good
    /// (the next requests fail) after the request was applied: set to the fragment.
    pub fail_after: std::sync::Mutex<Option<String>>,
    /// A path fragment whose requests never reach the target (they fail before they are sent).
    pub block: std::sync::Mutex<Option<String>>,
    /// A path fragment whose requests wait (until it is cleared) before they are sent.
    pub hold: std::sync::Mutex<Option<String>>,
    /// How many requests are waiting because of `hold`.
    pub held: AtomicUsize,
    /// How many requests `block` turned away.
    pub blocked: AtomicUsize,
}

/// The target's wire with the faults of a flaky network.
#[derive(Clone)]
pub struct FlakyWire {
    pub inner: AppWire,
    pub faults: Arc<Faults>,
}

#[async_trait]
impl Transport for FlakyWire {
    async fn send(&self, request: WireRequest) -> Result<WireResponse, ClientError> {
        if self.faults.down.load(Ordering::SeqCst) {
            return Err(ClientError::Transport("the target is down".into()));
        }
        let path = request.path.clone();
        let blocked = self.faults.block.lock().unwrap().clone();
        if blocked.is_some_and(|fragment| path.contains(&fragment)) {
            self.faults.blocked.fetch_add(1, Ordering::SeqCst);
            return Err(ClientError::Transport(
                "the target cannot be reached".into(),
            ));
        }
        let held = self.faults.hold.lock().unwrap().clone();
        if held.is_some_and(|fragment| path.contains(&fragment)) {
            self.faults.held.fetch_add(1, Ordering::SeqCst);
            while self.faults.hold.lock().unwrap().is_some() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            self.faults.held.fetch_sub(1, Ordering::SeqCst);
        }
        self.faults.sent.fetch_add(1, Ordering::SeqCst);
        let response = self.inner.send(request).await?;
        let trigger = self.faults.fail_after.lock().unwrap().clone();
        if let Some(fragment) = trigger
            && path.contains(&fragment)
        {
            self.faults.down.store(true, Ordering::SeqCst);
            *self.faults.fail_after.lock().unwrap() = None;
            return Err(ClientError::Transport("the answer was lost".into()));
        }
        let left = self.faults.lose_answers.load(Ordering::SeqCst);
        if left > 0 {
            self.faults.lose_answers.store(left - 1, Ordering::SeqCst);
            return Err(ClientError::Transport("the answer was lost".into()));
        }
        Ok(response)
    }
}

/// The factory the source world uses: every address reaches the test target.
pub struct ToTarget(pub FlakyWire);

impl TransportFactory for ToTarget {
    fn transport(&self, _address: &str) -> Result<Arc<dyn Transport>, ClientError> {
        Ok(Arc::new(self.0.clone()))
    }
}

/// A fast pace for the source's steps.
pub fn tuning() -> SourceTuning {
    SourceTuning {
        restore_poll: Duration::from_millis(50),
        upload_retry: Retry {
            attempts: 2,
            backoff: Duration::from_millis(1),
        },
        resumes: 5,
        resume_wait: Duration::from_millis(10),
        link_headroom_hours: 12,
        freeze: Some(crate::fx::opts()),
        moved: MovedTuning {
            commit_base: Duration::from_millis(50),
            commit_max: Duration::from_millis(200),
            retention_tick: Duration::from_millis(100),
        },
        export_adjust: None,
    }
}

/// A source world, a target and the way between them.
pub struct Rig {
    /// A directory standing in for the plugin store (the source's `plugins.store_dir`).
    pub plugins: tempfile::TempDir,
    pub w: World,
    pub dst: Dst,
    pub faults: Arc<Faults>,
    pub restarts: Restarts,
}

impl Rig {
    pub fn new(bin: &str) -> LocalFuture<'_, Self> {
        Self::with(bin, &[], &[])
    }

    /// A rig whose source runs `tune` on its tuning.
    pub fn tuned<'a>(
        bin: &'a str,
        source: &'a [(&'a str, &'a str)],
        tune: impl FnOnce(&mut SourceTuning) + 'a,
    ) -> LocalFuture<'a, Self> {
        Box::pin(async move {
            let dst = Dst::new(bin, &[]).await;
            Self::over_with(bin, source, dst, tune).await
        })
    }

    pub fn with<'a>(
        bin: &'a str,
        source: &'a [(&'a str, &'a str)],
        target: &'a [(&'a str, &'a str)],
    ) -> LocalFuture<'a, Self> {
        Box::pin(async move {
            let dst = Dst::new(bin, target).await;
            Self::over(bin, source, dst).await
        })
    }

    /// A source world over an existing target.
    pub fn over<'a>(
        bin: &'a str,
        source: &'a [(&'a str, &'a str)],
        dst: Dst,
    ) -> LocalFuture<'a, Self> {
        Self::over_with(bin, source, dst, |_| {})
    }

    /// As [`over`](Self::over), with `tune` changing the pace and the seams of the source's steps.
    pub fn over_with<'a>(
        bin: &'a str,
        source: &'a [(&'a str, &'a str)],
        dst: Dst,
        tune: impl FnOnce(&mut SourceTuning) + 'a,
    ) -> LocalFuture<'a, Self> {
        Box::pin(Self::build(bin, source, dst, tune))
    }

    /// A source world whose way back is real (OV4g): the hub waits `hub` for a dial, and a
    /// loopback public origin may still wait for a computer.
    pub fn reverse<'a>(
        bin: &'a str,
        source: &'a [(&'a str, &'a str)],
        dst: Dst,
        hub: wrapt_relocation::reverse::HubTuning,
    ) -> LocalFuture<'a, Self> {
        Box::pin(Self::build_hooked(
            bin,
            source,
            dst,
            |_| {},
            move |hooks| {
                hooks.reverse = Arc::new(wrapt_relocation::reverse::ReverseHub::new(hub));
                hooks.allow_loopback_source = true;
            },
        ))
    }

    /// A source world whose move seams `hooked` changes (OV4g2: the paired machine's link).
    pub fn hooked<'a>(
        bin: &'a str,
        source: &'a [(&'a str, &'a str)],
        dst: Dst,
        hooked: impl FnOnce(&mut MoveHooks) + 'a,
    ) -> LocalFuture<'a, Self> {
        Box::pin(Self::build_hooked(bin, source, dst, |_| {}, hooked))
    }

    async fn build(
        bin: &str,
        source: &[(&str, &str)],
        dst: Dst,
        tune: impl FnOnce(&mut SourceTuning),
    ) -> Self {
        Self::build_hooked(bin, source, dst, tune, |_| {}).await
    }

    async fn build_hooked(
        bin: &str,
        source: &[(&str, &str)],
        dst: Dst,
        tune: impl FnOnce(&mut SourceTuning),
        hooked: impl FnOnce(&mut MoveHooks),
    ) -> Self {
        let mut pace = tuning();
        tune(&mut pace);
        let faults = Arc::new(Faults::default());
        let restarts = Restarts::default();
        let mut hooks = MoveHooks {
            reexec: Arc::new(restarts.clone()),
            transports: Arc::new(ToTarget(FlakyWire {
                inner: dst.wire.clone(),
                faults: faults.clone(),
            })),
            tuning: pace,
            ..MoveHooks::default()
        };
        hooked(&mut hooks);
        let mut settings: Vec<(&str, &str)> = vec![
            ("WRAPT__RELOCATION__PG_BIN_DIR", bin),
            ("WRAPT__RELOCATION__PART_BYTES", "262144"),
        ];
        settings.extend_from_slice(source);
        let w = World::with_hooks(&settings, |_| {}, Some(Arc::new(hooks))).await;
        assert_eq!(PFX, "hns-test");
        let plugins = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(plugins.path().join("by-hash/aa")).unwrap();
        std::fs::write(
            plugins.path().join("by-hash/aa/plugin.bin"),
            b"plugin bytes",
        )
        .unwrap();
        w.t.app
            .platform
            .settings
            .update(
                &crate::mv::cx(&w.t),
                "plugins.store_dir",
                wrapt_settings::SettingPatch::Merge(json!(plugins.path().to_str().unwrap())),
                None,
            )
            .await
            .unwrap();
        Self {
            plugins,
            w,
            dst,
            faults,
            restarts,
        }
    }

    /// The target's public origin.
    pub fn target_origin(&self) -> String {
        self.dst
            .t
            .app
            .platform
            .identity
            .config()
            .public_origin
            .as_str()
            .trim_end_matches('/')
            .to_owned()
    }

    /// The setup link the target printed.
    pub fn link(&self) -> String {
        format!("https://target.example/setup#token={}", self.dst.code)
    }

    /// Tom has no password: he needs a one-time link at the new address.
    pub async fn tom_needs_a_link(&self) {
        sqlx::query("DELETE FROM identity.credential WHERE user_id = $1 AND kind = 'password'")
            .bind(TOM.as_uuid())
            .execute(self.w.t.test.admin())
            .await
            .unwrap();
    }

    pub async fn call(&self, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        self.call_as(&self.w.maya, method, path, body).await
    }

    pub async fn call_as(
        &self,
        who: &crate::fx::Browser,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let response = send(&self.w.http, who.req(method, path, body), None).await;
        let status = response.status();
        (status, body_json(response).await)
    }

    /// Maya signed in now (after a test moved the clock, her first session is stale).
    pub async fn maya_again(&self) -> crate::fx::Browser {
        crate::fx::browser(&self.w.t, &self.w.http, crate::support::MAYA).await
    }

    /// The way to the target, as the source's moved server and host commands use it.
    pub fn transports(&self) -> ToTarget {
        ToTarget(FlakyWire {
            inner: self.dst.wire.clone(),
            faults: self.faults.clone(),
        })
    }

    /// Puts a file object in the source's store and a row in its database (they move, and they
    /// are deleted with the copy).
    pub async fn seed_file(&self) {
        crate::mv::row(&self.w, "Plan the move").await;
        self.w
            .t
            .app
            .platform
            .files
            .store
            .put_object(
                "hns-test-files",
                "a/report.txt",
                "text/plain",
                b"quarterly numbers".to_vec(),
            )
            .await
            .unwrap();
    }

    /// The switch, with `keep_fallback`.
    pub async fn switch(&self, keep_fallback: bool) -> Value {
        let (status, body) = self
            .post(
                "/api/v1/admin/move:switch",
                Some(json!({"keep_fallback": keep_fallback})),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }

    /// The tasks a moved server starts with, over this source's store and database.
    pub fn moved_tasks(&self) -> wrapt_app::relocation::moved::AppMovedTasks {
        self.moved_tasks_with(None)
    }

    /// As [`moved_tasks`](Self::moved_tasks), with a runner follow that the retention stops
    /// before it deletes the copy (OV4g).
    pub fn moved_tasks_with(
        &self,
        follow: Option<wrapt_app::relocation::follow::Follow>,
    ) -> wrapt_app::relocation::moved::AppMovedTasks {
        self.moved_tasks_over(
            follow,
            Arc::new(ToTarget(FlakyWire {
                inner: self.dst.wire.clone(),
                faults: self.faults.clone(),
            })),
            None,
        )
    }

    /// A moved server's tasks for the way back (OV4g): `Via::Reverse` goes over `hub`, which the
    /// route of the moved server fills when the computer dials it again.
    pub fn moved_tasks_reverse(
        &self,
        hub: Arc<wrapt_relocation::reverse::ReverseHub>,
    ) -> wrapt_app::relocation::moved::AppMovedTasks {
        use wrapt_relocation::crypto::{Key32, Sealer};
        use wrapt_relocation::reverse::{ReverseRoute, ReverseTransports, Waits};
        let platform = &self.w.t.app.platform;
        let sealer = Ok(Sealer::new(Key32::new(
            wrapt_relocation::config::DEV_SEAL_KEY,
        )));
        let route = ReverseRoute::new(
            Waits::new(platform.db.clone(), platform.clock.clone(), sealer),
            hub.clone(),
            None,
        );
        let over = Arc::new(ReverseTransports::new(
            Arc::new(ToTarget(FlakyWire {
                inner: self.dst.wire.clone(),
                faults: self.faults.clone(),
            })),
            hub,
        ));
        self.moved_tasks_over(None, over, Some(route))
    }

    fn moved_tasks_over(
        &self,
        follow: Option<wrapt_app::relocation::follow::Follow>,
        transports: Arc<dyn TransportFactory>,
        reverse: Option<Arc<wrapt_relocation::reverse::ReverseRoute>>,
    ) -> wrapt_app::relocation::moved::AppMovedTasks {
        use wrapt_app::relocation::moved::{AppMovedTasks, AppRetention};
        let app = &self.w.t.app;
        let platform = &app.platform;
        let retention = AppRetention::new(
            platform.db.clone(),
            platform.clock.clone(),
            platform.files.store.clone(),
            platform.files.inventory.clone(),
            platform.files.config.bucket_prefix.clone(),
            app.migrator_options().clone(),
            // The directory the cutover recorded (the settings go with the copy).
            None,
        );
        let retention = match &follow {
            Some(follow) => retention.with_follow(follow.clone()),
            None => retention,
        };
        let tasks = AppMovedTasks::new(
            Ok(wrapt_relocation::crypto::Sealer::new(
                wrapt_relocation::crypto::Key32::new(wrapt_relocation::config::DEV_SEAL_KEY),
            )),
            transports,
            tuning().moved,
            Arc::new(retention),
        );
        let tasks = match follow {
            Some(follow) => tasks.with_follow(follow),
            None => tasks,
        };
        match reverse {
            Some(route) => tasks.with_reverse(route),
            None => tasks,
        }
    }

    /// Starts a moved server's tasks (the commit loop and the fallback timer) on the source.
    pub fn start_moved_tasks(&self) -> tokio_util::sync::CancellationToken {
        use wrapt_app::relocation::serve::MovedHooks;
        let token = tokio_util::sync::CancellationToken::new();
        let platform = &self.w.t.app.platform;
        self.moved_tasks()
            .spawn(platform.db.clone(), platform.clock.clone(), token.clone());
        token
    }

    /// As [`start_moved_tasks`](Self::start_moved_tasks), with the moved server's runner follow:
    /// it tells the paired runners once the new server confirmed (OV4g).
    pub fn start_moved_tasks_following(
        &self,
        follow: wrapt_app::relocation::follow::Follow,
    ) -> tokio_util::sync::CancellationToken {
        use wrapt_app::relocation::serve::MovedHooks;
        let token = tokio_util::sync::CancellationToken::new();
        let platform = &self.w.t.app.platform;
        self.moved_tasks_with(Some(follow)).spawn(
            platform.db.clone(),
            platform.clock.clone(),
            token.clone(),
        );
        token
    }

    pub async fn get(&self, path: &str) -> (StatusCode, Value) {
        self.call("GET", path, None).await
    }

    pub async fn post(&self, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        self.call("POST", path, Some(body.unwrap_or_else(|| json!({}))))
            .await
    }

    pub async fn connect(&self) -> Value {
        let (status, body) = self
            .post(
                "/api/v1/admin/move/target:connect",
                Some(json!({"setup_link": self.link()})),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }

    /// The move as the page reads it.
    pub async fn view(&self) -> Value {
        let (status, body) = self.get("/api/v1/admin/move").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }

    pub async fn state(&self) -> String {
        self.view().await["attempt"]["state"]
            .as_str()
            .unwrap_or("none")
            .to_owned()
    }

    /// Waits until the attempt is in one of `states`; returns the view.
    pub async fn until(&self, states: &[&str]) -> Value {
        for _ in 0..1200 {
            let view = self.view().await;
            let state = view["attempt"]["state"].as_str().unwrap_or("none");
            if states.contains(&state) {
                return view;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!(
            "the attempt did not reach {states:?}: {}",
            self.view().await
        );
    }

    /// Connects, starts and waits for `ready`.
    pub async fn ready(&self) -> Value {
        self.connect().await;
        let (status, body) = self.post("/api/v1/admin/move:start", None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        self.until(&["ready", "failed"]).await
    }

    /// Waits until the new server of the last cancelled attempt has let go and this Wrapt knows.
    pub async fn released(&self) {
        for _ in 0..1200 {
            let pending: bool = sqlx::query_scalar(
                "SELECT target_release_pending FROM relocation.attempt WHERE state = 'cancelled' \
                 ORDER BY created_at DESC, id DESC LIMIT 1",
            )
            .fetch_one(self.w.t.test.admin())
            .await
            .unwrap();
            if !pending {
                assert_eq!(self.dst.receive().await.0, "released");
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!(
            "the new server did not let go: {:?}",
            self.dst.receive().await
        );
    }

    /// Waits until a request that `faults.hold` names is on its way.
    pub async fn held(&self) {
        for _ in 0..1200 {
            if self.faults.held.load(Ordering::SeqCst) > 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("no request was held");
    }

    pub async fn attempt_id(&self) -> Uuid {
        sqlx::query_scalar("SELECT id FROM relocation.attempt ORDER BY created_at DESC LIMIT 1")
            .fetch_one(self.w.t.test.admin())
            .await
            .unwrap()
    }
}
