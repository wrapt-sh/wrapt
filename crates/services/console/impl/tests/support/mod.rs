#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::sync::{
    Arc, RwLock,
    atomic::{AtomicBool, Ordering},
};

use async_trait::async_trait;
use sha2::{Digest, Sha256};
use uuid::Uuid;
use wrapt_console::{
    ConsoleConfig, ConsoleDeps, ConsoleService, GatewayCtx, RecordingStore, RecordingTiming,
    StoreError, testing::MemoryStore,
};
use wrapt_console_api::access::{AclVisibility, ThreadAcl, ThreadRole};
use wrapt_console_api::{
    ConsoleAccess, ConsoleAccessError, SandboxRef, SandboxRunState, SandboxState, ThreadConsole,
};
use wrapt_core::{
    Actor, Ctx,
    id::UserId,
    principal::{Principal, PrincipalKind, Role},
    time::ManualClock,
};
use wrapt_events::Events;
use wrapt_identity::{Identity, IdentityConfig, IdentityDeps, RuntimeEnv, TracingSink};
use wrapt_testkit::{TestDb, manual_clock};

/// The fixture admin (`fixtures/people.json`, first person).
pub const USER: UserId =
    UserId::from_uuid(Uuid::from_u128(0x0192_f000_0000_7000_8000_0000_0000_d001));
pub const ACCOUNT: Uuid = Uuid::from_u128(17);
pub const THREAD: Uuid = Uuid::from_u128(101);

/// A service account the access seam (not the configuration) names a gateway (LC1).
pub const LOCAL_ACCOUNT: Uuid = Uuid::from_u128(18);

pub struct FakeAccess {
    pub machine: RwLock<String>,
    pub role: RwLock<ThreadRole>,
    pub acl: RwLock<ThreadAcl>,
    /// The account `accepts_gateway` answers yes for (the managed console's, LC1).
    pub gateway: RwLock<Option<Uuid>>,
    /// Since when the current machine runs.
    pub running_since: RwLock<Option<jiff::Timestamp>>,
}

impl Default for FakeAccess {
    fn default() -> Self {
        Self {
            machine: RwLock::new("machine-1".into()),
            role: RwLock::new(ThreadRole::Owner),
            acl: RwLock::new(acl()),
            gateway: RwLock::new(None),
            running_since: RwLock::new(None),
        }
    }
}

pub fn acl() -> ThreadAcl {
    ThreadAcl {
        visibility: AclVisibility::Restricted,
        principals: vec![USER.as_uuid()],
        data_class: Some("recordings.private".into()),
        data_classes: Vec::new(),
    }
}

#[async_trait]
impl ConsoleAccess for FakeAccess {
    async fn access(
        &self,
        _: &Ctx,
        key: &str,
        user: UserId,
    ) -> Result<Option<ThreadConsole>, ConsoleAccessError> {
        if user != USER || !["TH-1", "TH-2", "TH-3", "TH-4", "TH-5", "TH-6", "TH-7"].contains(&key)
        {
            return Ok(None);
        }
        Ok(Some(ThreadConsole {
            thread_id: THREAD,
            thread_key: key.into(),
            role: match key {
                "TH-2" => ThreadRole::Collaborator,
                "TH-3" => ThreadRole::Viewer,
                _ => *self.role.read().unwrap(),
            },
            sandbox: (key != "TH-6").then(|| SandboxRef {
                sandbox_id: "th-1".into(),
                machine_id: self.machine.read().unwrap().clone(),
                state: if key == "TH-4" {
                    SandboxRunState::Suspended
                } else {
                    SandboxRunState::Ready
                },
            }),
            frozen: key == "TH-5",
            // TH-7 runs on this computer's managed runner (LC1).
            local: key == "TH-7",
            running_since: *self.running_since.read().unwrap(),
        }))
    }
    fn accepts_gateway(&self, account: Uuid) -> bool {
        *self.gateway.read().unwrap() == Some(account)
    }
    async fn sandbox(
        &self,
        _: &Ctx,
        sandbox: &str,
    ) -> Result<Option<SandboxState>, ConsoleAccessError> {
        Ok((sandbox == "th-1").then(|| SandboxState {
            sandbox_id: sandbox.into(),
            thread_id: THREAD,
            thread_key: "TH-1".into(),
            machine_id: Some(self.machine.read().unwrap().clone()),
            state: SandboxRunState::Ready,
            acl: self.acl.read().unwrap().clone(),
        }))
    }
}

pub struct World {
    pub test: TestDb,
    pub clock: Arc<ManualClock>,
    pub access: Arc<FakeAccess>,
    pub store: Arc<MemoryStore>,
    pub deps: ConsoleDeps,
    pub svc: ConsoleService,
}

impl World {
    pub async fn new() -> Self {
        let test = TestDb::new().await.unwrap();
        let clock = manual_clock();
        let identity = Identity::new(
            IdentityDeps {
                db: test.db().clone(),
                clock: clock.clone(),
                sink: Arc::new(TracingSink),
                membership: vec![],
            },
            serde_json::from_value::<IdentityConfig>(
                serde_json::json!({"public_origin":"http://localhost:5173"}),
            )
            .unwrap(),
            &RuntimeEnv {
                env_name: "development".into(),
                listen_addrs: vec![],
                in_container: false,
            },
        )
        .unwrap();
        identity
            .load_fixture_people(&wrapt_identity::FIXTURE_PEOPLE)
            .await
            .unwrap();
        let access = Arc::new(FakeAccess::default());
        let store = Arc::new(MemoryStore::default());
        let config = ConsoleConfig {
            gateway_url: Some("ws://localhost:8090".into()),
            preview_domain: Some("preview.localhost:8090".into()),
            preview_scheme: "http".into(),
            gateway_accounts: vec![ACCOUNT],
            ..Default::default()
        };
        let deps = ConsoleDeps {
            db: test.db().clone(),
            identity,
            events: Events::builder()
                .module(wrapt_console::module_events())
                .build()
                .unwrap(),
            access: access.clone(),
            store: Some(store.clone()),
            config: Arc::new(config),
        };
        let svc = ConsoleService::new(deps.clone()).unwrap();
        Self {
            test,
            clock,
            access,
            store,
            deps,
            svc,
        }
    }
    pub fn cx(&self) -> Ctx {
        self.principal(Principal::new(USER, Role::Member, PrincipalKind::Session))
    }
    pub fn principal(&self, p: Principal) -> Ctx {
        Ctx::builder(Actor::User { user_id: p.user_id }, p, self.clock.clone())
            .build()
            .unwrap()
    }
    pub fn gateway(&self) -> GatewayCtx {
        let p = Principal::new(
            wrapt_core::principal::SYSTEM_USER_ID,
            Role::Member,
            PrincipalKind::ServiceAccount,
        )
        .with_scopes(["sandbox:admin".parse().unwrap()].into_iter().collect());
        self.svc
            .gateway_context(&self.principal(p), ACCOUNT)
            .unwrap()
    }
    pub async fn tunnel(&self) {
        self.svc
            .register_tunnel(
                &self.gateway(),
                wrapt_console_api::dto::TunnelRegisterRequest {
                    sandbox_id: "th-1".into(),
                    thread_key: "TH-1".into(),
                    machine_id: "machine-1".into(),
                },
            )
            .await
            .unwrap();
    }
    pub fn advance(&self, seconds: i64) {
        self.clock.advance(jiff::SignedDuration::from_secs(seconds));
    }
    pub fn registration(&self) -> wrapt_console_api::dto::RecordingRegister {
        use wrapt_core::time::Clock;
        wrapt_console_api::dto::RecordingRegister {
            recording_id: Uuid::now_v7(),
            thread_key: "TH-1".into(),
            sandbox_id: "th-1".into(),
            machine_id: "machine-1".into(),
            window: "shell".into(),
            pane: "%1".into(),
            seq: 0,
            started_at: self.clock.now().as_jiff(),
            ended_at: self.clock.now().as_jiff(),
            bytes: 5,
            sha256: digest(b"hello"),
        }
    }
    pub async fn audits(&self, action: &str) -> Vec<serde_json::Value> {
        sqlx::query_scalar("SELECT details FROM audit.entry WHERE action = $1")
            .bind(action)
            .fetch_all(self.test.admin())
            .await
            .unwrap()
    }
}

pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
pub fn final_key(r: &wrapt_console_api::dto::RecordingRegister) -> String {
    format!(
        "recordings/{}/{}/{}-{}/{}.cast.gz",
        r.thread_key, r.window, r.pane, r.recording_id, r.seq
    )
}

/// One gate: the next call stops at it until the test opens it.
pub struct Gate {
    armed: AtomicBool,
    entered: tokio::sync::Semaphore,
    open: tokio::sync::Semaphore,
}
impl Default for Gate {
    fn default() -> Self {
        Self {
            armed: AtomicBool::new(false),
            entered: tokio::sync::Semaphore::new(0),
            open: tokio::sync::Semaphore::new(0),
        }
    }
}
impl Gate {
    async fn pass(&self) {
        if self.armed.swap(false, Ordering::SeqCst) {
            self.entered.add_permits(1);
            self.open.acquire().await.unwrap().forget();
        }
    }
    pub fn arm(&self) {
        self.armed.store(true, Ordering::SeqCst);
    }
    /// Resolves when a call is waiting at the gate.
    pub async fn entered(&self) {
        tokio::time::timeout(std::time::Duration::from_secs(20), self.entered.acquire())
            .await
            .expect("a call reaches the gate")
            .unwrap()
            .forget();
    }
    pub fn release(&self) {
        self.open.add_permits(1);
    }
}

/// A recording store whose `copy` and `delete` can be paused (the next call only) and whose
/// `delete` can be made to fail.
pub struct GatedStore {
    pub inner: Arc<MemoryStore>,
    pub copy: Gate,
    pub delete: Gate,
    pub fail_delete: AtomicBool,
    /// `copy` writes the object, then reports an error (an uncertain outcome).
    pub fail_copy_after_write: AtomicBool,
}
impl GatedStore {
    pub fn new(inner: Arc<MemoryStore>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            copy: Gate::default(),
            delete: Gate::default(),
            fail_delete: AtomicBool::new(false),
            fail_copy_after_write: AtomicBool::new(false),
        })
    }
}
#[async_trait]
impl RecordingStore for GatedStore {
    async fn presign_put(&self, key: &str, ttl: std::time::Duration) -> Result<String, StoreError> {
        self.inner.presign_put(key, ttl).await
    }
    async fn head(&self, key: &str) -> Result<Option<u64>, StoreError> {
        self.inner.head(key).await
    }
    async fn sha256(&self, key: &str) -> Result<[u8; 32], StoreError> {
        self.inner.sha256(key).await
    }
    async fn copy(&self, from: &str, to: &str) -> Result<(), StoreError> {
        self.copy.pass().await;
        self.inner.copy(from, to).await?;
        if self.fail_copy_after_write.swap(false, Ordering::SeqCst) {
            return Err(StoreError);
        }
        Ok(())
    }
    async fn delete(&self, key: &str) -> Result<(), StoreError> {
        self.delete.pass().await;
        if self.fail_delete.load(Ordering::SeqCst) {
            return Err(StoreError);
        }
        self.inner.delete(key).await
    }
    async fn list(&self, prefix: &str) -> Result<Vec<String>, StoreError> {
        self.inner.list(prefix).await
    }
}

/// Short claim timing for tests; `quarantine` is the production 15 minutes unless a test moves
/// the claim back.
pub fn timing() -> RecordingTiming {
    RecordingTiming {
        wait: std::time::Duration::from_secs(20),
        poll: std::time::Duration::from_millis(50),
        lease: std::time::Duration::from_secs(120),
        renew_every: std::time::Duration::from_millis(200),
        grace: std::time::Duration::from_secs(30),
        quarantine: std::time::Duration::from_secs(15 * 60),
    }
}

impl World {
    /// A service over a gated store (the in-memory store `w.store` behind it) with `timing`.
    pub fn gated(&self, timing: RecordingTiming) -> (ConsoleService, Arc<GatedStore>) {
        let gated = GatedStore::new(self.store.clone());
        let mut deps = self.deps.clone();
        deps.store = Some(gated.clone());
        let svc = ConsoleService::new(deps)
            .unwrap()
            .with_recording_timing(timing);
        (svc, gated)
    }
    /// Registers a chunk and uploads its staging object; returns the request and staging key.
    pub async fn staged(&self) -> (wrapt_console_api::dto::RecordingRegister, String) {
        let req = self.registration();
        let staging = self
            .svc
            .register_chunk(&self.gateway(), req.clone())
            .await
            .unwrap()
            .staging_key
            .unwrap();
        self.store.put(&staging, b"hello".to_vec());
        (req, staging)
    }
    /// Backends of this database that sit idle inside a transaction.
    pub async fn idle_in_transaction(&self) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() \
             AND state LIKE 'idle in transaction%'",
        )
        .fetch_one(self.test.admin())
        .await
        .unwrap()
    }
    /// Whether the chunk row can be locked at once (nobody holds it).
    pub async fn row_unlocked(&self, id: Uuid) -> bool {
        let mut tx = self.test.admin().begin().await.unwrap();
        let got = sqlx::query(
            "SELECT 1 FROM console.recording WHERE recording_id = $1 FOR UPDATE NOWAIT",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .is_ok();
        let _ = tx.rollback().await;
        got
    }
    /// Whether the chunk's lease is in the past.
    pub async fn claim_expired(&self, id: Uuid) -> bool {
        sqlx::query_scalar(
            "SELECT claim_until <= clock_timestamp() FROM console.recording WHERE recording_id = $1",
        )
        .bind(id)
        .fetch_one(self.test.admin())
        .await
        .unwrap()
    }
    /// `(claim set, claim kind)` of the chunk.
    pub async fn claim_of(&self, id: Uuid) -> (bool, Option<String>) {
        sqlx::query_as(
            "SELECT claim IS NOT NULL, claim_kind FROM console.recording WHERE recording_id = $1",
        )
        .bind(id)
        .fetch_one(self.test.admin())
        .await
        .unwrap()
    }
    /// Moves the claim's lease `seconds` into the past (`0` = just expired).
    pub async fn expire_claim(&self, id: Uuid, seconds: i64) {
        let mut tx = self.test.admin().begin().await.unwrap();
        sqlx::query("SET LOCAL lock_timeout = '3s'")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE console.recording SET claim_until = clock_timestamp() - make_interval(secs => $2::int) \
             WHERE recording_id = $1",
        )
        .bind(id)
        .bind(i32::try_from(seconds + 1).unwrap())
        .execute(&mut *tx)
        .await
        .expect("the claim columns can be updated (no row lock is held)");
        tx.commit().await.unwrap();
    }
}
