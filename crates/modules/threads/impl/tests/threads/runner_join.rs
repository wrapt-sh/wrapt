//! OV4d2: the join token (sealed, swept), and the joiner in the
//! link hub that dials a waiting server with it.

use std::sync::Arc;

use uuid::Uuid;
use wrapt_runner_pairing::PairingToken;
use wrapt_threads::runner::join::{self, JoinRow};
use wrapt_threads::seats::{AesSeatSecrets, SeatSecrets};
use wrapt_threads_api::ThreadsError;

use super::support::*;

// --- T6: the join token ------------------------------------------------------------------------

async fn issue(fx: &Fx, profile: &str) -> join::IssuedJoin {
    join::issue_join_token_alone(&fx.deps, Some(profile), Uuid::now_v7())
        .await
        .unwrap()
}

async fn row_of(fx: &Fx, id: Uuid) -> JoinRow {
    join::row_alone(&fx.deps, id).await.unwrap().unwrap()
}

/// A pairing row in `state`, as the claim or the joiner would have recorded it.
async fn pairing(fx: &Fx, state: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO threads.runner_pairing
            (id, profile, method, state, public_key, fingerprint, hostname, kind, backend_identity,
             account_id, account_name, created_at)
         VALUES ($1, $2, 'token', $3, 'ssh-ed25519 AAAA', 'SHA256:x', 'host', 'docker', 'docker:x',
                 $4, $5, now())",
    )
    .bind(id)
    .bind(format!("p-{}", &id.simple().to_string()[..8]))
    .bind(state)
    .bind(Uuid::now_v7())
    .bind(format!("runner-{}", id.simple()))
    .execute(fx.test.admin())
    .await
    .unwrap();
    id
}

async fn use_token(fx: &Fx, token: Uuid, pairing: Uuid) {
    sqlx::query(
        "UPDATE threads.runner_pairing_token
         SET used_at = now(), pairing_id = $2, key_fingerprint = 'SHA256:x', join_state = 'joined'
         WHERE id = $1",
    )
    .bind(token)
    .bind(pairing)
    .execute(fx.test.admin())
    .await
    .unwrap();
}

async fn expire(fx: &Fx, token: Uuid) {
    // The tests' clock is not the database's: expire against the clock the code reads.
    let past =
        wrapt_core::Timestamp::from_jiff(fx.now().as_jiff() - std::time::Duration::from_secs(60));
    sqlx::query("UPDATE threads.runner_pairing_token SET expires_at = $2 WHERE id = $1")
        .bind(token)
        .bind(past)
        .execute(fx.test.admin())
        .await
        .unwrap();
}

async fn sealed(fx: &Fx, token: Uuid) -> bool {
    sqlx::query_scalar(
        "SELECT join_sealed IS NOT NULL AND join_nonce IS NOT NULL AND join_key_id IS NOT NULL
         FROM threads.runner_pairing_token WHERE id = $1",
    )
    .bind(token)
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn a_join_token_is_sealed_and_opens_only_under_its_own_id() {
    let fx = Fx::new().await;
    let a = issue(&fx, "edge-a").await;
    let b = issue(&fx, "edge-b").await;
    assert_ne!(a.id, b.id);

    // The stored hash is the token's hash (OV4b's claim finds it), and the sealed value opens
    // to the very token.
    let row = row_of(&fx, a.id).await;
    let opened = join::open_join_token(&fx.deps, &row).expect("the sealed token opens");
    assert_eq!(opened.as_str(), a.token.as_str());
    let hash: Vec<u8> =
        sqlx::query_scalar("SELECT token_hash FROM threads.runner_pairing_token WHERE id = $1")
            .bind(a.id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(hash, a.token.hash().to_vec());
    // Sealed, not stored in the clear.
    let stored: Vec<u8> =
        sqlx::query_scalar("SELECT join_sealed FROM threads.runner_pairing_token WHERE id = $1")
            .bind(a.id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(
        !String::from_utf8_lossy(&stored).contains(a.token.as_str()),
        "the token is sealed"
    );

    // Moving A's sealed value to B's row: it does not open there (associated data is the id).
    sqlx::query(
        "UPDATE threads.runner_pairing_token b
         SET join_sealed = a.join_sealed, join_nonce = a.join_nonce, join_key_id = a.join_key_id
         FROM threads.runner_pairing_token a WHERE a.id = $1 AND b.id = $2",
    )
    .bind(a.id)
    .bind(b.id)
    .execute(fx.test.admin())
    .await
    .unwrap();
    assert!(join::open_join_token(&fx.deps, &row_of(&fx, b.id).await).is_none());
    // And B's own token no longer opens either way; A's still does.
    assert!(join::open_join_token(&fx.deps, &row_of(&fx, a.id).await).is_some());
}

#[tokio::test]
async fn a_changed_seat_key_does_not_open_a_join_token() {
    let mut fx = Fx::new().await;
    let a = issue(&fx, "edge-a").await;
    let other: Arc<dyn SeatSecrets> = Arc::new(AesSeatSecrets::new(Some([7u8; 32])));
    let row = row_of(&fx, a.id).await;
    fx.deps.seats = other;
    assert!(join::open_join_token(&fx.deps, &row).is_none());
}

#[tokio::test]
async fn a_join_token_cannot_be_issued_without_seat_key() {
    let mut fx = Fx::new().await;
    fx.deps.seats = Arc::new(AesSeatSecrets::new(None));
    let error = join::issue_join_token_alone(&fx.deps, Some("edge-a"), Uuid::now_v7())
        .await
        .expect_err("refused");
    match error {
        ThreadsError::PairingUnavailable(text) => assert!(text.contains("seat_key"), "{text}"),
        other => panic!("{other:?}"),
    }
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM threads.runner_pairing_token")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 0, "no token row without the key");
}

#[tokio::test]
async fn the_debug_of_a_join_row_prints_no_secret() {
    let fx = Fx::new().await;
    let a = issue(&fx, "edge-a").await;
    let row = row_of(&fx, a.id).await;
    let text = format!("{row:?}");
    assert!(text.contains("redacted"), "{text}");
    let raw: Vec<u8> =
        sqlx::query_scalar("SELECT join_sealed FROM threads.runner_pairing_token WHERE id = $1")
            .bind(a.id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(!text.contains(&format!("{raw:?}")), "{text}");
    assert!(!text.contains(a.token.as_str()), "{text}");
    let issued = format!("{a:?}");
    assert!(!issued.contains(a.token.as_str()), "{issued}");
}

#[tokio::test]
async fn the_sweep_clears_expired_confirmed_and_ended_tokens_and_keeps_a_pending_rejoin() {
    let fx = Fx::new().await;
    let unused = issue(&fx, "unused").await;
    let expired = issue(&fx, "expired").await;
    let confirmed = issue(&fx, "confirmed").await;
    let cancelled = issue(&fx, "cancelled").await;
    let replaced = issue(&fx, "replaced").await;
    let pending = issue(&fx, "pending").await;
    expire(&fx, expired.id).await;
    for (token, state) in [
        (&confirmed, "confirmed"),
        (&cancelled, "cancelled"),
        (&replaced, "replaced"),
        (&pending, "pending"),
    ] {
        let p = pairing(&fx, state).await;
        use_token(&fx, token.id, p).await;
    }
    for token in [
        &unused, &expired, &confirmed, &cancelled, &replaced, &pending,
    ] {
        assert!(sealed(&fx, token.id).await);
    }

    let cleared = join::sweep(&fx.deps).await.unwrap();
    assert_eq!(cleared, 4);
    assert!(
        sealed(&fx, unused.id).await,
        "an unused live token keeps it"
    );
    assert!(
        sealed(&fx, pending.id).await,
        "a used token whose pairing is still pending may need a re-join"
    );
    for token in [&expired, &confirmed, &cancelled, &replaced] {
        assert!(!sealed(&fx, token.id).await);
        let row = row_of(&fx, token.id).await;
        assert!(join::open_join_token(&fx.deps, &row).is_none());
    }
    // A second sweep has nothing to do; an expired pending one is cleared at expiry.
    assert_eq!(join::sweep(&fx.deps).await.unwrap(), 0);
    expire(&fx, pending.id).await;
    assert_eq!(join::sweep(&fx.deps).await.unwrap(), 1);
    assert!(!sealed(&fx, pending.id).await);
}

#[tokio::test]
async fn the_address_and_the_join_view() {
    let fx = Fx::new().await;
    let a = issue(&fx, "edge-a").await;
    let view = join::join_of_alone(&fx.deps, a.id).await.unwrap().unwrap();
    assert_eq!(
        (view.state.as_str(), view.address.as_deref()),
        ("waiting", None)
    );
    assert_eq!(view.expires_at, a.expires_at);

    assert!(
        join::set_address_alone(&fx.deps, a.id, "203.0.113.20:8097")
            .await
            .unwrap()
    );
    let view = join::join_of_alone(&fx.deps, a.id).await.unwrap().unwrap();
    assert_eq!(view.address.as_deref(), Some("203.0.113.20:8097"));
    assert_eq!(view.state, "waiting");
    assert!(view.changed_at.is_some());

    // A later state, then a new address resets it.
    sqlx::query(
        "UPDATE threads.runner_pairing_token SET join_state = 'unreachable', join_detail = 'connect'
         WHERE id = $1",
    )
    .bind(a.id)
    .execute(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        join::join_of_alone(&fx.deps, a.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        "unreachable"
    );
    assert!(
        join::set_address_alone(&fx.deps, a.id, "203.0.113.21")
            .await
            .unwrap()
    );
    let view = join::join_of_alone(&fx.deps, a.id).await.unwrap().unwrap();
    assert_eq!(view.address.as_deref(), Some("203.0.113.21"));
    assert_eq!(view.state, "waiting");

    // Expired and unused: `expired`, and no new address.
    expire(&fx, a.id).await;
    let view = join::join_of_alone(&fx.deps, a.id).await.unwrap().unwrap();
    assert_eq!(view.state, "expired");
    assert!(
        !join::set_address_alone(&fx.deps, a.id, "203.0.113.22")
            .await
            .unwrap()
    );
    // A used one keeps its recorded state and takes no address.
    let b = issue(&fx, "edge-b").await;
    let p = pairing(&fx, "pending").await;
    use_token(&fx, b.id, p).await;
    assert!(
        !join::set_address_alone(&fx.deps, b.id, "203.0.113.23")
            .await
            .unwrap()
    );
    assert_eq!(
        join::join_of_alone(&fx.deps, b.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        "joined"
    );
    // An OV4b token (no join columns) is not a join token.
    let plain = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO threads.runner_pairing_token
            (id, token_hash, profile, adopt, created_at, created_by, expires_at)
         VALUES ($1, $2, 'plain', false, now(), $3, now() + interval '1 hour')",
    )
    .bind(plain)
    .bind(&[3u8; 32][..])
    .bind(Uuid::now_v7())
    .execute(fx.test.admin())
    .await
    .unwrap();
    assert!(
        join::join_of_alone(&fx.deps, plain)
            .await
            .unwrap()
            .is_none()
    );
    let _ = PairingToken::generate();
}

// --- T7: the joiner ----------------------------------------------------------------------------

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc as StdArc, Mutex};
use std::time::{Duration, SystemTime};

use axum::Router;
use serde_json::json;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use wrapt_db::lease::{AdvisoryKey, CompatLock};
use wrapt_runner_link::{AcceptedState, OpenError, StreamKind};
use wrapt_runner_pairing::server::machine_router_with_interval;
use wrapt_runner_pairing::{Joined, MachineKey, MachineSession, Metadata, PublicKey, sign_status};
use wrapt_threads::runner::link_key::load_or_create;
use wrapt_threads::sandbox::pairing_router;

use super::runner_link_hub::{
    MachineEnd, World, dials_api, http_over, link_key_of, lock_holder_pid, point_at, terminate,
    until, wrapt_peer,
};
use super::runner_pairing::{audit_rows, claim_for, count, meta, now_secs, post_claim};
use super::runner_pairing_guard::confirm;
use super::runner_pairing_k8s::k8s_meta;

/// A server waiting for Wrapt: the pairing listener in token mode, on loopback.
pub(super) struct TokenMachine {
    addr: SocketAddr,
    key: StdArc<MachineKey>,
    joined: StdArc<Mutex<Vec<Joined>>>,
    requests: StdArc<AtomicUsize>,
    task: JoinHandle<()>,
}

impl TokenMachine {
    pub(super) async fn start(fx: &Fx, token: &PairingToken, metadata: Metadata) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        Self::on(
            fx,
            listener,
            token,
            metadata,
            StdArc::new(MachineKey::generate().unwrap()),
        )
        .await
    }

    pub(super) async fn on(
        fx: &Fx,
        listener: TcpListener,
        token: &PairingToken,
        metadata: Metadata,
        key: StdArc<MachineKey>,
    ) -> Self {
        let addr = listener.local_addr().unwrap();
        let wrapt = load_or_create(&fx.deps).await.unwrap();
        let wrapt_key = PublicKey::parse(wrapt.public_line()).unwrap();
        // The tests' clock, held still: hello and join both happen "now".
        let now =
            SystemTime::UNIX_EPOCH + Duration::from_secs(u64::try_from(now_secs(fx)).unwrap());
        let session = StdArc::new(Mutex::new(MachineSession::with_token(
            token, wrapt_key, now,
        )));
        let joined: StdArc<Mutex<Vec<Joined>>> = StdArc::default();
        let requests = StdArc::new(AtomicUsize::new(0));
        let (seen, count_requests) = (joined.clone(), requests.clone());
        let app: Router = machine_router_with_interval(
            session,
            key.clone(),
            move || metadata.clone(),
            move |j| seen.lock().unwrap().push(j),
            move || now,
            Duration::ZERO,
        )
        .layer(axum::middleware::from_fn(
            move |req: axum::extract::Request, next: axum::middleware::Next| {
                let count_requests = count_requests.clone();
                async move {
                    count_requests.fetch_add(1, Ordering::SeqCst);
                    next.run(req).await
                }
            },
        ));
        let task = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });
        Self {
            addr,
            key,
            joined,
            requests,
            task,
        }
    }

    pub(super) fn joins(&self) -> Vec<Joined> {
        self.joined.lock().unwrap().clone()
    }

    fn requests(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }
}

impl Drop for TokenMachine {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn linked(mut metadata: Metadata) -> Metadata {
    metadata.link = Some(vec![1]);
    metadata
}

/// A port nothing listens on.
async fn closed_port() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    listener.local_addr().unwrap()
}

async fn token_row(fx: &Fx, id: Uuid) -> (Option<String>, Option<String>, bool, Option<Uuid>) {
    sqlx::query_as(
        "SELECT join_state, join_detail, used_at IS NOT NULL, pairing_id
         FROM threads.runner_pairing_token WHERE id = $1",
    )
    .bind(id)
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

async fn pairings(fx: &Fx) -> i64 {
    count(fx, "SELECT count(*) FROM threads.runner_pairing").await
}

async fn await_join_state(fx: &Fx, id: Uuid, want: &str) -> Option<String> {
    until(&format!("join_state {want}"), || async {
        let (state, detail, _, _) = token_row(fx, id).await;
        (state.as_deref() == Some(want)).then_some(detail)
    })
    .await
}

pub(super) async fn await_joined(fx: &Fx, id: Uuid) -> Uuid {
    until("the token is used by a join", || async {
        let (state, _, used, pairing) = token_row(fx, id).await;
        (used && state.as_deref() == Some("joined"))
            .then_some(pairing)
            .flatten()
    })
    .await
}

/// A token for `profile` and a machine waiting with it, whose address the token has been given.
async fn waiting(
    api: &super::support::http::Api,
    profile: &str,
    metadata: Metadata,
) -> (join::IssuedJoin, TokenMachine) {
    let fx = &api.fx;
    let token = issue(fx, profile).await;
    let machine = TokenMachine::start(fx, &token.token, metadata).await;
    assert!(
        join::set_address_alone(&fx.deps, token.id, &machine.addr.to_string())
            .await
            .unwrap()
    );
    (token, machine)
}

#[tokio::test]
async fn a_fresh_token_with_an_address_is_joined_and_the_pairing_is_recorded() {
    let api = dials_api().await;
    let fx = &api.fx;
    let (token, machine) = waiting(&api, "edge-1", linked(meta())).await;
    let world = World::new().await;
    let hub = world.hub(fx, &[1]).await;

    let pairing_id = await_joined(fx, token.id).await;
    #[allow(clippy::type_complexity)]
    let (method, state, direction, address, wrapt_fp, versions, profile, by): (
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<Vec<i16>>,
        String,
        Option<Uuid>,
    ) = sqlx::query_as(
        "SELECT method, state, link_direction, link_address, wrapt_key_fingerprint, link_versions,
                profile, created_by
         FROM threads.runner_pairing WHERE id = $1",
    )
    .bind(pairing_id)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    let wrapt = load_or_create(&fx.deps).await.unwrap();
    assert_eq!(
        (method.as_str(), state.as_str(), direction.as_deref()),
        ("token", "pending", Some("wrapt_dials"))
    );
    assert_eq!(address.as_deref(), Some(machine.addr.to_string().as_str()));
    assert_eq!(wrapt_fp.as_deref(), Some(wrapt.fingerprint()));
    assert_eq!(versions, Some(vec![1]));
    assert_eq!(profile, "edge-1");
    assert!(by.is_some());
    // The profile is the token's name and stays disabled.
    let (enabled, kind): (bool, String) =
        sqlx::query_as("SELECT enabled, kind FROM threads.runner_profile WHERE name = 'edge-1'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(!enabled);
    assert_eq!(kind, "docker");
    // The token records the machine's key and the join.
    let fp: Option<String> = sqlx::query_scalar(
        "SELECT key_fingerprint FROM threads.runner_pairing_token WHERE id = $1",
    )
    .bind(token.id)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(fp.as_deref(), Some(machine.key.fingerprint().as_str()));
    // The machine saw the recorded pairing id and Wrapt's key.
    let joins = machine.joins();
    assert_eq!(joins[0].pairing_id, pairing_id.to_string());
    // The hub is woken and dials the new pairing at once.
    until("the hub dials the recorded pairing", || async {
        (hub.hub().dials() >= 1).then_some(())
    })
    .await;
    world.stop().await;
}

#[tokio::test]
async fn nothing_is_delivered_before_the_fingerprint_is_confirmed() {
    let api = dials_api().await;
    let fx = &api.fx;
    let (token, machine) = waiting(&api, "edge-2", linked(meta())).await;
    // /control reaches the pairing routes of the sandbox listener.
    let app = Router::new().nest("/api/internal", pairing_router(fx.deps.clone()));
    let link_app = super::runner_link_hub::with_allow_list(app.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let sandbox = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    let world = World {
        sandbox,
        app: link_app,
        console: super::runner_link_hub::fixed_echo().await,
        clock: super::runner_link_hub::TestClock::new(),
        handles: Mutex::new(Vec::new()),
    };
    let _hub = world.hub(fx, &[1]).await;
    let pairing_id = await_joined(fx, token.id).await;

    // The machine's link end: pinned to Wrapt's key, named by the pairing id.
    let wrapt = wrapt_peer(fx).await;
    let end = MachineEnd::start(link_key_of(&machine.key), wrapt, pairing_id, &[1]).await;
    point_at(fx, pairing_id, end.addr).await;
    let (link, state) = end.next_link().await;
    assert_eq!(state, AcceptedState::Pending);
    assert!(matches!(
        link.open(StreamKind::ThreadCore).await,
        Err(OpenError::Forbidden)
    ));
    assert!(matches!(
        link.open(StreamKind::Console).await,
        Err(OpenError::Forbidden)
    ));
    // `status` over /control answers pending and no account token.
    let id = pairing_id.to_string();
    let body = serde_json::to_string(&sign_status(&machine.key, &id, now_secs(fx))).unwrap();
    let request = format!(
        "POST /api/internal/runner-pairing/v1/status HTTP/1.1\r\nhost: wrapt.example\r\n\
         content-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let (status, text) = http_over(&link, StreamKind::Control, &request).await;
    assert_eq!(status, 200, "{text}");
    let answer: serde_json::Value =
        serde_json::from_str(text.split_once("\r\n\r\n").map_or("", |(_, b)| b)).unwrap();
    assert_eq!(answer["state"], "pending", "{text}");
    assert!(
        answer.get("token").is_none_or(serde_json::Value::is_null),
        "{text}"
    );

    // `:enable` is refused until the fingerprint is confirmed with step-up, then works.
    let enable = |body: serde_json::Value| {
        api.call_as_session(
            "sess-admin",
            "POST",
            "/api/v1/admin/runners/{name}:enable",
            "/api/v1/admin/runners/edge-2:enable",
            &[],
            Some(body),
        )
    };
    let r = enable(json!({})).await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.reason(), "runner_unconfirmed");
    let stale = confirm(
        &api,
        "sess-admin-old",
        pairing_id,
        &machine.key.fingerprint(),
    )
    .await;
    assert_eq!(stale.status, 403, "{}", stale.body);
    let r = confirm(&api, "sess-admin", pairing_id, &machine.key.fingerprint()).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let r = enable(json!({"acknowledge": true})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    world.stop().await;
}

#[tokio::test]
async fn a_token_without_an_address_and_an_expired_token_are_never_dialed() {
    let api = dials_api().await;
    let fx = &api.fx;
    let no_address = issue(fx, "edge-3").await;
    let m1 = TokenMachine::start(fx, &no_address.token, linked(meta())).await;
    let expired = issue(fx, "edge-4").await;
    let m2 = TokenMachine::start(fx, &expired.token, linked(meta())).await;
    join::set_address_alone(&fx.deps, expired.id, &m2.addr.to_string())
        .await
        .unwrap();
    expire(fx, expired.id).await;
    let world = World::new().await;
    let hub = world.hub(fx, &[1]).await;
    until("the hub holds the lock", || async {
        hub.hub().is_holder().then_some(())
    })
    .await;
    // Several refresh intervals pass; the machines see nothing.
    for _ in 0..8 {
        hub.hub().refresh_now().await;
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert_eq!((m1.requests(), m2.requests()), (0, 0));
    assert_eq!(hub.hub().joining(), 0);
    assert_eq!(pairings(fx).await, 0);
    world.stop().await;
}

#[tokio::test]
async fn an_unreachable_address_is_retried_and_a_new_address_resets_the_state() {
    let api = dials_api().await;
    let fx = &api.fx;
    let token = issue(fx, "edge-5").await;
    let machine = TokenMachine::start(fx, &token.token, linked(meta())).await;
    let nowhere = closed_port().await;
    join::set_address_alone(&fx.deps, token.id, &nowhere.to_string())
        .await
        .unwrap();
    let world = World::new().await;
    let hub = world.hub(fx, &[1]).await;
    let detail = await_join_state(fx, token.id, "unreachable").await;
    assert_eq!(detail.as_deref(), Some("connect"));
    until("the joiner keeps trying", || async {
        (hub.hub().joining() == 1).then_some(())
    })
    .await;
    assert_eq!(pairings(fx).await, 0);
    // A typo is corrected: the state is `waiting` again and the machine is reached.
    join::set_address_alone(&fx.deps, token.id, &machine.addr.to_string())
        .await
        .unwrap();
    hub.hub().wake();
    await_joined(fx, token.id).await;
    assert_eq!(pairings(fx).await, 1);
    world.stop().await;
}

#[tokio::test]
async fn a_second_unreachable_address_is_reported_unreachable_too() {
    let api = dials_api().await;
    let fx = &api.fx;
    let token = issue(fx, "edge-5b").await;
    let first = closed_port().await;
    join::set_address_alone(&fx.deps, token.id, &first.to_string())
        .await
        .unwrap();
    let world = World::new().await;
    let hub = world.hub(fx, &[1]).await;
    await_join_state(fx, token.id, "unreachable").await;
    // A second address that is unreachable too: the state goes back to `waiting`, and the
    // failure of the new address is recorded again (the task's last write must not hide it).
    let second = closed_port().await;
    join::set_address_alone(&fx.deps, token.id, &second.to_string())
        .await
        .unwrap();
    // The tests' clock is held still: let the write throttle of repeated failures pass.
    world.clock.advance_secs(11);
    hub.hub().wake();
    let detail = await_join_state(fx, token.id, "unreachable").await;
    assert_eq!(detail.as_deref(), Some("connect"));
    world.stop().await;
}

#[tokio::test]
async fn a_machine_holding_another_token_is_refused_and_nothing_is_recorded() {
    let api = dials_api().await;
    let fx = &api.fx;
    let token = issue(fx, "edge-6").await;
    let other = PairingToken::generate().unwrap();
    let machine = TokenMachine::start(fx, &other, linked(meta())).await;
    join::set_address_alone(&fx.deps, token.id, &machine.addr.to_string())
        .await
        .unwrap();
    let world = World::new().await;
    let _hub = world.hub(fx, &[1]).await;
    let detail = await_join_state(fx, token.id, "refused").await;
    assert_eq!(detail.as_deref(), Some("token_invalid"));
    let (_, _, used, pairing) = token_row(fx, token.id).await;
    assert!(!used && pairing.is_none());
    assert_eq!(pairings(fx).await, 0);
    assert!(machine.joins().is_empty());
    world.stop().await;
}

#[tokio::test]
async fn a_machine_announcing_host_is_refused_and_audited() {
    let api = dials_api().await;
    let fx = &api.fx;
    let host = Metadata {
        kind: "host".to_owned(),
        ..linked(meta())
    };
    let (token, _machine) = waiting(&api, "edge-7", host).await;
    let world = World::new().await;
    let _hub = world.hub(fx, &[1]).await;
    let detail = await_join_state(fx, token.id, "refused").await;
    assert_eq!(detail.as_deref(), Some("paired_host_refused"));
    let audit = audit_rows(fx, "threads.runner_pairing_refused").await;
    assert!(!audit.is_empty(), "the refusal is audited");
    assert!(audit.iter().all(|(_, d)| !d.contains(token.token.as_str())));
    assert_eq!(pairings(fx).await, 0);
    let (_, _, used, _) = token_row(fx, token.id).await;
    assert!(!used);
    world.stop().await;
}

#[tokio::test]
async fn a_k8s_machine_joins_as_a_k8s_profile_that_is_isolated_and_wrapt_dials() {
    let api = dials_api().await;
    let fx = &api.fx;
    let (token, _machine) = waiting(&api, "cluster-7", linked(k8s_meta())).await;
    let world = World::new().await;
    let _hub = world.hub(fx, &[1]).await;
    let pairing_id = await_joined(fx, token.id).await;
    let (kind, cross, enabled): (String, String, bool) = sqlx::query_as(
        "SELECT kind, cross_thread, enabled FROM threads.runner_profile WHERE name = 'cluster-7'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        (kind.as_str(), cross.as_str(), enabled),
        ("k8s", "isolated", false)
    );
    let direction: Option<String> =
        sqlx::query_scalar("SELECT link_direction FROM threads.runner_pairing WHERE id = $1")
            .bind(pairing_id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(direction.as_deref(), Some("wrapt_dials"));
    world.stop().await;
}

#[tokio::test]
async fn a_machine_that_forgot_its_pairing_is_joined_again_with_the_recorded_id() {
    let api = dials_api().await;
    let fx = &api.fx;
    let (token, machine) = waiting(&api, "edge-8", linked(meta())).await;
    let world = World::new().await;
    let _hub = world.hub(fx, &[1]).await;
    let pairing_id = await_joined(fx, token.id).await;
    // The machine's link never connects (nothing serves it at the pairing address), so the
    // pairing stays pending and the joiner joins the waiting machine again.
    let joins_before = |n: usize| {
        let machine = &machine;
        async move { (machine.joins().len() > n).then_some(()) }
    };
    until("a re-join", || joins_before(1)).await;
    assert!(
        machine
            .joins()
            .iter()
            .all(|j| j.pairing_id == pairing_id.to_string()),
        "every join names the recorded pairing"
    );
    assert_eq!(pairings(fx).await, 1, "no second pairing");

    // After the sweep ran: a pending pairing keeps its sealed token, so the re-join goes on.
    join::sweep(&fx.deps).await.unwrap();
    assert!(sealed(fx, token.id).await);
    let n = machine.joins().len();
    until("a re-join after the sweep", || joins_before(n)).await;

    // After a Wrapt restart (the hub stopped and started again).
    world.stop().await;
    let n = machine.joins().len();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let _hub = world.hub(fx, &[1]).await;
    until("a re-join after the hub restarted", || joins_before(n)).await;
    assert_eq!(pairings(fx).await, 1);
    world.stop().await;
}

#[tokio::test]
async fn a_re_join_from_another_key_is_refused_and_audited() {
    let api = dials_api().await;
    let fx = &api.fx;
    let (token, _machine) = waiting(&api, "edge-9", linked(meta())).await;
    let world = World::new().await;
    let _hub = world.hub(fx, &[1]).await;
    let pairing_id = await_joined(fx, token.id).await;
    // Another server with the same token (a copy of the stolen token) answers at the address.
    let usurper = TokenMachine::start(fx, &token.token, linked(meta())).await;
    sqlx::query("UPDATE threads.runner_pairing_token SET join_address = $2 WHERE id = $1")
        .bind(token.id)
        .bind(usurper.addr.to_string())
        .execute(fx.test.admin())
        .await
        .unwrap();
    let audit = until("the re-join from another key is audited", || async {
        let rows = audit_rows(fx, "threads.runner_pairing_refused").await;
        rows.iter()
            .any(|(_, d)| d.contains("rejoin_key_changed"))
            .then_some(rows)
    })
    .await;
    assert!(audit.iter().all(|(_, d)| !d.contains(token.token.as_str())));
    assert_eq!(pairings(fx).await, 1);
    let (state, _, _, recorded) = token_row(fx, token.id).await;
    assert_eq!(state.as_deref(), Some("joined"), "the state is unchanged");
    assert_eq!(recorded, Some(pairing_id));
    world.stop().await;
}

#[tokio::test]
async fn only_the_lock_holder_joins() {
    let api = dials_api().await;
    let fx = &api.fx;
    let (token, machine) = waiting(&api, "edge-10", linked(meta())).await;
    // Another process holds the dialer's lock.
    let lock = CompatLock::try_acquire(&fx.deps.db, AdvisoryKey::Two(0x5752_4c4b, 1))
        .await
        .unwrap()
        .expect("the lock is free");
    let world = World::new().await;
    let hub = world.hub(fx, &[1]).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!hub.hub().is_holder());
    assert_eq!((machine.requests(), hub.hub().joining()), (0, 0));
    assert_eq!(pairings(fx).await, 0);
    // Once the holder lets go, this hub takes the lock and joins.
    lock.release().await;
    await_joined(fx, token.id).await;
    assert!(hub.hub().is_holder());
    world.stop().await;
}

#[tokio::test]
async fn losing_the_lock_stops_the_join_tasks() {
    let api = dials_api().await;
    let fx = &api.fx;
    let token = issue(fx, "edge-11").await;
    let nowhere = closed_port().await;
    join::set_address_alone(&fx.deps, token.id, &nowhere.to_string())
        .await
        .unwrap();
    let world = World::new().await;
    let first = world.hub(fx, &[1]).await;
    until("the first hub joins", || async {
        (first.hub().is_holder() && first.hub().joining() == 1).then_some(())
    })
    .await;
    let second = world.hub(fx, &[1]).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        second.hub().joining(),
        0,
        "a hub without the lock joins nothing"
    );

    let pid = lock_holder_pid(fx).await.expect("a lock holder");
    terminate(fx, pid).await;
    until("the second hub takes over", || async {
        (second.hub().is_holder() && second.hub().joining() == 1).then_some(())
    })
    .await;
    // The first hub notices its lost lock on its own schedule, possibly after the second took it.
    until("the join tasks stop with the lock", || async {
        (!first.hub().is_holder() && first.hub().joining() == 0).then_some(())
    })
    .await;
    world.stop().await;
}

#[tokio::test]
async fn a_join_and_a_claim_of_one_token_race_to_one_pairing() {
    let api = dials_api().await;
    let fx = &api.fx;
    let (token, machine) = waiting(&api, "edge-12", linked(meta())).await;
    let world = World::new().await;
    let claimant = MachineKey::generate().unwrap();
    let request = claim_for(fx, &claimant, &token.token, &meta());
    let _ = &machine;
    let (claimed, _hub) = tokio::join!(post_claim(fx, &request, "198.51.100.40"), async {
        world.hub(fx, &[1]).await
    });
    // Whoever won, there is one pairing and the token is used once.
    until("the token is used", || async {
        let (_, _, used, _) = token_row(fx, token.id).await;
        used.then_some(())
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(pairings(fx).await, 1, "claim status {}", claimed.status);
    let used: i64 = count(
        fx,
        "SELECT count(*) FROM threads.runner_pairing_token WHERE used_at IS NOT NULL",
    )
    .await;
    assert_eq!(used, 1);
    world.stop().await;
}

// --- T11: the address routes -------------------------------------------------------------------

const ADDRESS: &str = "/api/v1/admin/runner-pairing-tokens/{id}:address";
const JOIN: &str = "/api/v1/admin/runner-pairing-tokens/{id}/join";

fn address_uri(id: Uuid) -> String {
    format!("/api/v1/admin/runner-pairing-tokens/{id}:address")
}

fn join_uri(id: Uuid) -> String {
    format!("/api/v1/admin/runner-pairing-tokens/{id}/join")
}

async fn post_address(
    api: &super::support::http::Api,
    session: &str,
    id: Uuid,
    address: &str,
) -> super::support::http::Reply {
    api.call_as_session(
        session,
        "POST",
        ADDRESS,
        &address_uri(id),
        &[],
        Some(json!({"address": address})),
    )
    .await
}

async fn get_join(
    api: &super::support::http::Api,
    session: &str,
    id: Uuid,
) -> super::support::http::Reply {
    api.call_as_session(session, "GET", JOIN, &join_uri(id), &[], None)
        .await
}

/// A server row of `provider` that holds `token`.
async fn server_with(fx: &Fx, provider: &str, token: Uuid, ip: Option<&str>) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO threads.cloud_server
            (id, provider, name, region, size, state, token_id, tag, created_at, updated_at,
             public_ipv4, connection_id, connection_scope, provider_ref)
         VALUES ($1, $2, $3, 'r', 's', 'requested', $4, $5, now(), now(), $6, $7, $8, $9)",
    )
    .bind(id)
    .bind(provider)
    .bind(format!("srv-{}", &id.simple().to_string()[24..]))
    .bind(token)
    .bind(format!("wrapt-server-{id}"))
    .bind(ip)
    .bind((provider == "digitalocean").then(Uuid::now_v7))
    .bind((provider == "digitalocean").then_some("org"))
    .bind("100")
    .execute(fx.test.admin())
    .await
    .unwrap();
    id
}

#[tokio::test]
async fn only_an_admin_reads_and_only_an_admin_with_a_recent_sign_in_sets_the_address() {
    let api = dials_api().await;
    let t = issue(&api.fx, "edge-1").await;
    for (method, template, uri, body) in [
        ("GET", JOIN, join_uri(t.id), None),
        (
            "POST",
            ADDRESS,
            address_uri(t.id),
            Some(json!({"address": "203.0.113.5"})),
        ),
    ] {
        let member = api
            .call_as_session("sess-ann", method, template, &uri, &[], body.clone())
            .await;
        assert_eq!(member.status, 403, "member {method}: {}", member.body);
        let agent = api
            .call("tok-agent", method, template, &uri, &[], body)
            .await;
        assert_eq!(agent.status, 403, "agent {method}: {}", agent.body);
    }
    let old = post_address(&api, "sess-admin-old", t.id, "203.0.113.5").await;
    assert_eq!(old.status, 403, "{}", old.body);
    assert_eq!(old.code(), "step_up_required");
    // Reading needs no recent sign-in.
    let r = get_join(&api, "sess-admin-old", t.id).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["state"], "waiting");
    assert!(r.body["address"].is_null() || r.body.get("address").is_none());
    assert_eq!(
        join::join_of_alone(&api.fx.deps, t.id)
            .await
            .unwrap()
            .unwrap()
            .address,
        None
    );
}

#[tokio::test]
async fn the_address_of_a_helm_token_is_set_replaced_and_read_back() {
    let api = dials_api().await;
    let fx = &api.fx;
    let t = issue(fx, "edge-1").await;
    // No port: the join port is added.
    let r = post_address(&api, "sess-admin", t.id, " 203.0.113.5 ").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["token_id"], t.id.to_string());
    assert_eq!(r.body["address"], "203.0.113.5:8097");
    assert_eq!(r.body["state"], "waiting");
    assert!(r.body["expires_at"].is_string());
    // The recorded state is reset when the address is replaced, and the new port is kept.
    sqlx::query("UPDATE threads.runner_pairing_token SET join_state = 'unreachable' WHERE id = $1")
        .bind(t.id)
        .execute(fx.test.admin())
        .await
        .unwrap();
    let r = get_join(&api, "sess-admin", t.id).await;
    assert_eq!(r.body["state"], "unreachable");
    let r = post_address(&api, "sess-admin", t.id, "k8s-lb.example:2222").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["address"], "k8s-lb.example:2222");
    assert_eq!(r.body["state"], "waiting");
    let r = get_join(&api, "sess-admin", t.id).await;
    assert_eq!(r.body["address"], "k8s-lb.example:2222");
    // An IPv6 literal gets the port too.
    let r = post_address(&api, "sess-admin", t.id, "[2001:db8::1]").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["address"], "[2001:db8::1]:8097");
}

#[tokio::test]
async fn a_bad_address_an_unknown_token_and_a_plain_token_are_refused() {
    let api = dials_api().await;
    let fx = &api.fx;
    let t = issue(fx, "edge-1").await;
    for bad in [
        "",
        "http://203.0.113.5",
        "a b",
        "user@203.0.113.5",
        "x/y",
        "203.0.113.5:0",
        "host:99999",
        "host:abc",
    ] {
        let r = post_address(&api, "sess-admin", t.id, bad).await;
        assert_eq!(r.status, 422, "{bad:?}: {}", r.body);
        assert_eq!(r.code(), "validation_failed", "{bad:?}");
    }
    assert_eq!(
        join::join_of_alone(&fx.deps, t.id)
            .await
            .unwrap()
            .unwrap()
            .address,
        None
    );
    let unknown = Uuid::now_v7();
    assert_eq!(
        post_address(&api, "sess-admin", unknown, "203.0.113.5")
            .await
            .status,
        404
    );
    assert_eq!(get_join(&api, "sess-admin", unknown).await.status, 404);
    // A token of OV4b is not a join token.
    let plain = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO threads.runner_pairing_token
            (id, token_hash, profile, adopt, created_at, created_by, expires_at)
         VALUES ($1, $2, 'plain', false, now(), $3, now() + interval '1 hour')",
    )
    .bind(plain)
    .bind(&[4u8; 32][..])
    .bind(Uuid::now_v7())
    .execute(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        post_address(&api, "sess-admin", plain, "203.0.113.5")
            .await
            .status,
        404
    );
    assert_eq!(get_join(&api, "sess-admin", plain).await.status, 404);
}

#[tokio::test]
async fn a_used_or_expired_token_takes_no_address() {
    let api = dials_api().await;
    let fx = &api.fx;
    let used = issue(fx, "edge-u").await;
    let p = pairing(fx, "pending").await;
    use_token(fx, used.id, p).await;
    let r = post_address(&api, "sess-admin", used.id, "203.0.113.5").await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.code(), "conflict");
    assert_eq!(
        get_join(&api, "sess-admin", used.id).await.body["state"],
        "joined"
    );
    let lapsed = issue(fx, "edge-e").await;
    expire(fx, lapsed.id).await;
    let r = post_address(&api, "sess-admin", lapsed.id, "203.0.113.5").await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(
        get_join(&api, "sess-admin", lapsed.id).await.body["state"],
        "expired"
    );
}

#[tokio::test]
async fn a_digitalocean_servers_token_is_refused_and_an_aws_servers_address_is_also_its_ip() {
    let api = dials_api().await;
    let fx = &api.fx;
    let digital = issue(fx, "edge-d").await;
    server_with(fx, "digitalocean", digital.id, None).await;
    let r = post_address(&api, "sess-admin", digital.id, "203.0.113.5").await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.code(), "conflict");
    assert!(
        r.body
            .to_string()
            .contains("Wrapt reads this server's address itself."),
        "{}",
        r.body
    );
    assert_eq!(
        join::join_of_alone(&fx.deps, digital.id)
            .await
            .unwrap()
            .unwrap()
            .address,
        None
    );
    // AWS: the address and the row's public address.
    let aws = issue(fx, "edge-a").await;
    let server = server_with(fx, "aws", aws.id, None).await;
    let r = post_address(&api, "sess-admin", aws.id, "198.51.100.7").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["address"], "198.51.100.7:8097");
    let ip: Option<String> =
        sqlx::query_scalar("SELECT public_ipv4 FROM threads.cloud_server WHERE id = $1")
            .bind(server)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(ip.as_deref(), Some("198.51.100.7"));
    // Replacing it with another port changes the host part only.
    let r = post_address(&api, "sess-admin", aws.id, "198.51.100.8:2222").await;
    assert_eq!(r.status, 200, "{}", r.body);
    let ip: Option<String> =
        sqlx::query_scalar("SELECT public_ipv4 FROM threads.cloud_server WHERE id = $1")
            .bind(server)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(ip.as_deref(), Some("198.51.100.8"));
}

#[tokio::test]
async fn setting_an_address_is_audited_without_the_token() {
    let api = dials_api().await;
    let fx = &api.fx;
    let t = issue(fx, "edge-1").await;
    let r = post_address(&api, "sess-admin", t.id, "203.0.113.5").await;
    assert_eq!(r.status, 200, "{}", r.body);
    let rows = audit_rows(fx, "threads.runner_join_address_set").await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    let (outcome, details) = &rows[0];
    assert_eq!(outcome, "success");
    assert!(details.contains(&t.id.to_string()), "{details}");
    assert!(
        details.contains("edge-1") && details.contains("203.0.113.5:8097"),
        "{details}"
    );
    assert!(!details.contains("wrpt_pair_"), "{details}");
    // A refusal is not audited as a change.
    let _ = post_address(&api, "sess-admin", Uuid::now_v7(), "203.0.113.5").await;
    assert_eq!(
        audit_rows(fx, "threads.runner_join_address_set")
            .await
            .len(),
        1
    );
}

#[tokio::test]
async fn a_server_shows_its_join_and_its_firewall_port() {
    let api = dials_api().await;
    let fx = &api.fx;
    let t = issue(fx, "edge-1").await;
    let server = server_with(fx, "aws", t.id, None).await;
    sqlx::query("UPDATE threads.cloud_server SET firewall_port = 8097 WHERE id = $1")
        .bind(server)
        .execute(fx.test.admin())
        .await
        .unwrap();
    let uri = format!("/api/v1/admin/runner-servers/{server}");
    let r = api
        .call_as_session(
            "sess-admin",
            "GET",
            "/api/v1/admin/runner-servers/{id}",
            &uri,
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["firewall_port"], 8097);
    assert_eq!(r.body["join"]["token_id"], t.id.to_string());
    assert_eq!(r.body["join"]["state"], "waiting");
    // Without a join token the fields are absent.
    let plain = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO threads.cloud_server
            (id, provider, name, region, size, state, tag, created_at, updated_at)
         VALUES ($1, 'aws', 'plain-1', 'r', 's', 'requested', 'wrapt-server-plain', now(), now())",
    )
    .bind(plain)
    .execute(fx.test.admin())
    .await
    .unwrap();
    let uri = format!("/api/v1/admin/runner-servers/{plain}");
    let r = api
        .call_as_session(
            "sess-admin",
            "GET",
            "/api/v1/admin/runner-servers/{id}",
            &uri,
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(
        r.body.get("join").is_none() && r.body.get("firewall_port").is_none(),
        "{}",
        r.body
    );
}
