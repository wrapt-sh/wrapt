//! Shared test support: a migrated database, an [`Identity`] with a recording sink and a manual
//! clock, contexts for an admin with and without a recent sign-in, and a larger pool.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

pub mod fake_issuer;
pub mod generic;
pub mod magic;
pub mod passkey;
pub mod password;
pub mod virtual_authenticator;
pub mod web;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_core::future::BoxFuture;
use http::{HeaderMap, HeaderValue};
use url::Url;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::time::{Clock, ManualClock, Timestamp};
use wrapt_db::{Db, Tx};
use wrapt_identity::{
    Authentication, CredentialRequest, Identity, IdentityConfig, IdentityDeps, IdentityError,
    IdentityEvent, IdentityEventSink, Listener, MembershipProvider, NewSession, RuntimeEnv,
    SeedUser, SignInMethod, StartSession, VerifiedGoogleIdentity,
};
use wrapt_testkit::{TestDb, ctx_for, manual_clock};

/// Records every event in order.
#[derive(Debug, Default)]
pub struct RecordingSink {
    events: Mutex<Vec<IdentityEvent>>,
}

impl RecordingSink {
    pub fn events(&self) -> Vec<IdentityEvent> {
        self.events.lock().unwrap().clone()
    }

    pub fn take(&self) -> Vec<IdentityEvent> {
        std::mem::take(&mut *self.events.lock().unwrap())
    }
}

impl IdentityEventSink for RecordingSink {
    fn record<'a>(
        &'a self,
        _tx: &'a mut Tx,
        event: IdentityEvent,
    ) -> BoxFuture<'a, Result<(), IdentityError>> {
        Box::pin(async move {
            self.events.lock().unwrap().push(event);
            Ok(())
        })
    }
}

/// A membership provider returning fixed sets.
pub struct FixedSets(pub Vec<Uuid>);

impl MembershipProvider for FixedSets {
    fn sets_for(&self, _user: UserId) -> BoxFuture<'_, Result<Vec<Uuid>, IdentityError>> {
        let sets = self.0.clone();
        Box::pin(async move { Ok(sets) })
    }
}

/// A sink that fails, to prove an event error aborts the write.
pub struct FailingSink;

impl IdentityEventSink for FailingSink {
    fn record<'a>(
        &'a self,
        _tx: &'a mut Tx,
        _event: IdentityEvent,
    ) -> BoxFuture<'a, Result<(), IdentityError>> {
        Box::pin(async { Err(IdentityError::Internal("the sink failed")) })
    }
}

pub const MAYA: UserId =
    UserId::from_uuid(Uuid::from_u128(0x0192_aaaa_0000_7000_8000_0000_0000_0001));
pub const TOM: UserId =
    UserId::from_uuid(Uuid::from_u128(0x0192_aaaa_0000_7000_8000_0000_0000_0002));
pub const ZOE: UserId =
    UserId::from_uuid(Uuid::from_u128(0x0192_aaaa_0000_7000_8000_0000_0000_0003));

pub fn seeds() -> [SeedUser<'static>; 3] {
    [
        SeedUser {
            id: MAYA,
            email: "maya@wrapt.example",
            handle: "@maya",
            display_name: "Maya Lind",
            role: Role::Admin,
        },
        SeedUser {
            id: TOM,
            email: "tom@wrapt.example",
            handle: "@tom",
            display_name: "Tom Becker",
            role: Role::Member,
        },
        SeedUser {
            id: ZOE,
            email: "zoe@wrapt.example",
            handle: "@zoe",
            display_name: "Zoe Hart",
            role: Role::Admin,
        },
    ]
}

pub fn base_config() -> IdentityConfig {
    let mut c = IdentityConfig::new(Url::parse("http://localhost:5173").unwrap());
    c.workspace_domains = vec!["wrapt.example".to_owned()];
    c.bootstrap_admins = vec!["boss@wrapt.example".to_owned()];
    c
}

pub fn dev_env() -> RuntimeEnv {
    RuntimeEnv {
        env_name: "development".to_owned(),
        listen_addrs: vec!["127.0.0.1:8080".parse().unwrap()],
        in_container: false,
    }
}

pub struct Fixture {
    pub test: TestDb,
    pub identity: Identity,
    pub sink: Arc<RecordingSink>,
    pub clock: Arc<ManualClock>,
}

pub async fn fixture() -> Fixture {
    fixture_with(base_config(), vec![]).await
}

pub async fn fixture_with(
    config: IdentityConfig,
    membership: Vec<Arc<dyn MembershipProvider>>,
) -> Fixture {
    let test = TestDb::new().await.unwrap();
    let db = test.db().clone();
    build(test, db, config, membership)
}

pub fn build(
    test: TestDb,
    db: Db,
    config: IdentityConfig,
    membership: Vec<Arc<dyn MembershipProvider>>,
) -> Fixture {
    let clock = manual_clock();
    let sink = Arc::new(RecordingSink::default());
    let dyn_clock: Arc<dyn Clock> = clock.clone();
    let identity = Identity::new(
        IdentityDeps {
            db,
            clock: dyn_clock,
            sink: sink.clone(),
            membership,
        },
        config,
        &dev_env(),
    )
    .unwrap();
    Fixture {
        test,
        identity,
        sink,
        clock,
    }
}

/// [`Identity::new`] over `test`'s database, for a configuration that may be refused.
pub fn build_result(test: &TestDb, config: IdentityConfig) -> Result<Identity, IdentityError> {
    let clock: Arc<dyn Clock> = manual_clock();
    Identity::new(
        IdentityDeps {
            db: test.db().clone(),
            clock,
            sink: Arc::new(RecordingSink::default()),
            membership: vec![],
        },
        config,
        &dev_env(),
    )
}

/// Another [`Identity`] over the same database, clock and a fresh recording sink.
pub fn another(f: &Fixture, config: IdentityConfig) -> (Identity, Arc<RecordingSink>) {
    let sink = Arc::new(RecordingSink::default());
    let clock: Arc<dyn Clock> = f.clock.clone();
    let identity = Identity::new(
        IdentityDeps {
            db: f.test.db().clone(),
            clock,
            sink: sink.clone(),
            membership: vec![],
        },
        config,
        &dev_env(),
    )
    .unwrap();
    (identity, sink)
}

/// A `Db` with `n` connections, each running as `harness_app`, for tests that need more than the
/// four of `TestDb::db()`.
pub fn big_db(test: &TestDb, n: u32) -> Db {
    let pool = Db::pool_options(n, Duration::from_secs(30))
        .after_connect(|conn, _meta| {
            Box::pin(async move {
                sqlx::raw_sql("SET SESSION AUTHORIZATION harness_app")
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .connect_lazy_with(test.connect_options());
    Db::from_pool(pool, Duration::from_secs(10))
}

pub fn google(sub: &str, email: &str) -> VerifiedGoogleIdentity {
    VerifiedGoogleIdentity {
        sub: sub.to_owned(),
        email: email.to_owned(),
        email_verified: true,
        hd: Some("wrapt.example".to_owned()),
        name: Some("Fictional Person".to_owned()),
        picture: Some("https://avatars.example/p.png".to_owned()),
    }
}

/// An admin session context whose sign-in is `age_secs` old at the fixture clock's current time.
pub fn admin_cx(f: &Fixture, id: UserId, age_secs: i64) -> Ctx {
    cx_with(f, id, Role::Admin, PrincipalKind::Session, Some(age_secs))
}

pub fn cx_with(
    f: &Fixture,
    id: UserId,
    role: Role,
    kind: PrincipalKind,
    auth_age_secs: Option<i64>,
) -> Ctx {
    let mut p = Principal::new(id, role, kind);
    if let Some(age) = auth_age_secs {
        let at = Timestamp::from_jiff(f.clock.now().as_jiff().checked_sub(jiff_secs(age)).unwrap());
        p = p.with_auth_time(at);
    }
    ctx_for(p, f.clock.clone())
}

fn jiff_secs(s: i64) -> jiff::SignedDuration {
    jiff::SignedDuration::from_secs(s)
}

/// A configuration whose public origin is `https`.
pub fn https_config() -> IdentityConfig {
    let mut c = IdentityConfig::new(Url::parse("https://wrapt.example").unwrap());
    c.workspace_domains = vec!["wrapt.example".to_owned()];
    c
}

/// Moves the fixture clock forward.
pub fn advance(f: &Fixture, secs: i64) {
    f.clock.advance(jiff::SignedDuration::from_secs(secs));
}

/// A password sign-in of `user` in process (no request context): the identity service's own
/// session creation, as the password route calls it.
pub async fn sign_in(f: &Fixture, user: UserId) -> NewSession {
    f.identity
        .start_session(StartSession::new(user, SignInMethod::Password))
        .await
        .unwrap()
}

/// The `name=value` pair of a `Set-Cookie` value.
pub fn cookie_pair(set_cookie: &str) -> &str {
    set_cookie.split(';').next().unwrap()
}

/// Request headers carrying the cookie of a `Set-Cookie` value.
pub fn cookie_headers(set_cookie: &str) -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(
        http::header::COOKIE,
        HeaderValue::from_str(cookie_pair(set_cookie)).unwrap(),
    );
    h
}

/// Request headers carrying a Bearer token.
pub fn bearer(token: &str) -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(
        http::header::AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
    );
    h
}

/// `authenticate` on the public listener.
pub async fn authenticate(
    identity: &Identity,
    headers: &HeaderMap,
) -> Result<Authentication, IdentityError> {
    identity
        .authenticate(&CredentialRequest {
            headers,
            listener: Listener::Public,
            peer_ip: None,
        })
        .await
}

/// A member's session context with a recent sign-in.
pub fn member_cx(f: &Fixture, id: UserId) -> Ctx {
    cx_with(f, id, Role::Member, PrincipalKind::Session, Some(60))
}

/// Holds inside the writing transaction (after the writes, before the commit) until released.
pub struct HoldSink {
    pub entered: std::sync::atomic::AtomicBool,
    pub released: std::sync::atomic::AtomicBool,
}

impl HoldSink {
    pub fn new() -> Arc<HoldSink> {
        Arc::new(HoldSink {
            entered: false.into(),
            released: false.into(),
        })
    }

    pub async fn wait_entered(&self) {
        while !self.entered.load(std::sync::atomic::Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    pub fn release(&self) {
        self.released
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

impl IdentityEventSink for HoldSink {
    fn record<'a>(
        &'a self,
        _tx: &'a mut Tx,
        _event: IdentityEvent,
    ) -> BoxFuture<'a, Result<(), IdentityError>> {
        use std::sync::atomic::Ordering::SeqCst;
        Box::pin(async move {
            self.entered.store(true, SeqCst);
            while !self.released.load(SeqCst) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Ok(())
        })
    }
}

/// An [`Identity`] over `db` and the fixture's clock whose events go to `sink`.
pub fn with_sink(f: &Fixture, db: &Db, sink: Arc<dyn IdentityEventSink>) -> Identity {
    let clock: Arc<dyn Clock> = f.clock.clone();
    Identity::new(
        IdentityDeps {
            db: db.clone(),
            clock,
            sink,
            membership: vec![],
        },
        base_config(),
        &dev_env(),
    )
    .unwrap()
}

/// Gates `user` again, the way an invite redemption leaves a member or admin: clears
/// `onboarded_at` and drops the cached principal.
pub async fn pending_user(f: &Fixture, user: UserId) {
    sqlx::query("UPDATE identity.\"user\" SET onboarded_at = NULL WHERE id = $1")
        .bind(user.as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    f.identity.evict_cached_user(user);
}

/// Provisions the person of `google` through a member invite written straight into the table
/// (created by the system user), the way an admin's invite would let them in.
pub async fn provision_invited(
    f: &Fixture,
    google: &VerifiedGoogleIdentity,
) -> Result<wrapt_identity::User, IdentityError> {
    let hash = invite_hash_for(f, &google.email).await;
    f.identity.provision_google(google, Some(&hash)).await
}

/// Writes a member invite for `email` straight into the table and returns its token hash.
pub async fn invite_hash_for(f: &Fixture, email: &str) -> Vec<u8> {
    use sha2::Digest as _;
    let email = email.trim().to_lowercase();
    let hash: Vec<u8> = sha2::Sha256::digest(email.as_bytes()).to_vec();
    let now = f.clock.now();
    let expires = Timestamp::from_jiff(now.as_jiff().checked_add(jiff_secs(86_400)).unwrap());
    sqlx::query(
        "INSERT INTO identity.invite (id, email, role, token_hash, created_by, created_at, expires_at, delivery)
         VALUES ($1, $2, 'member', $3, $4, $5, $6, 'link')",
    )
    .bind(Uuid::now_v7())
    .bind(&email)
    .bind(&hash)
    .bind(wrapt_core::principal::SYSTEM_USER_ID.as_uuid())
    .bind(now)
    .bind(expires)
    .execute(f.test.admin())
    .await
    .unwrap();
    hash
}

/// Marks setup complete without an admin, for tests that exercise the sign-in page on an instance
/// that is already set up (a pending instance with no admin sends `/auth/login` to `/setup`).
pub async fn complete_setup_row(f: &Fixture) {
    sqlx::query("UPDATE identity.instance SET setup_completed_at = now()")
        .execute(f.test.admin())
        .await
        .unwrap();
}
