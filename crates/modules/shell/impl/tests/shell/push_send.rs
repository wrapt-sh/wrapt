//! Sending Web Push (OS3f T4): the payload is encrypted for the subscription and carries a VAPID
//! header that verifies; the push service's answers drive the subscription and the job; the
//! destination policy refuses what must not be called; and a notification of a registered type
//! reaches a fake push service through the consumer and the worker, one job per device.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use aws_lc_rs::aead::{AES_128_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use hmac::{Hmac, Mac};
use p256::ecdsa::signature::Verifier as _;
use p256::ecdsa::{Signature, VerifyingKey};
use p256::{PublicKey, SecretKey};
use rand::RngCore as _;
use rand::rngs::OsRng;
use sha2::Sha256;
use support::{ASSIGNED, Fx, raise_for, user};
use uuid::Uuid;
use wrapt_jobs::JobState;
use wrapt_shell::push::{
    NewSubscription, PushPolicy, PushSender, Resolver, SendOutcome, Subscription, VapidKey,
    active_key, get_subscription, list_subscriptions, set_push_enabled, upsert,
};
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle, jobs_of_kind};

// ------------------------------------------------------------------------------ fake service

#[derive(Debug, Clone)]
struct Hit {
    path: String,
    headers: HeaderMap,
    body: Vec<u8>,
}

#[derive(Default)]
struct Shared {
    hits: Mutex<Vec<Hit>>,
    /// Scripted statuses per path, consumed in order; `201` when empty.
    script: Mutex<HashMap<String, VecDeque<u16>>>,
}

struct Fake {
    addr: SocketAddr,
    shared: Arc<Shared>,
}

async fn handle(
    State(shared): State<Arc<Shared>>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path = uri.path().to_owned();
    shared.hits.lock().unwrap().push(Hit {
        path: path.clone(),
        headers,
        body: body.to_vec(),
    });
    let status = shared
        .script
        .lock()
        .unwrap()
        .get_mut(&path)
        .and_then(VecDeque::pop_front)
        .unwrap_or(201);
    match status {
        302 => (StatusCode::FOUND, [("location", "/trap")]).into_response(),
        429 => (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "7")]).into_response(),
        other => StatusCode::from_u16(other).unwrap().into_response(),
    }
}

impl Fake {
    async fn start() -> Self {
        let shared = Arc::new(Shared::default());
        let app = Router::new().fallback(handle).with_state(shared.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self { addr, shared }
    }

    fn endpoint(&self, path: &str) -> String {
        format!("https://{}/{path}", self.addr)
    }

    fn script(&self, path: &str, statuses: &[u16]) {
        self.shared
            .script
            .lock()
            .unwrap()
            .insert(format!("/{path}"), statuses.iter().copied().collect());
    }

    fn hits(&self, path: &str) -> Vec<Hit> {
        self.shared
            .hits
            .lock()
            .unwrap()
            .iter()
            .filter(|h| h.path == format!("/{path}"))
            .cloned()
            .collect()
    }

    fn all_hits(&self) -> usize {
        self.shared.hits.lock().unwrap().len()
    }
}

// ------------------------------------------------------------------------------- receiver

/// A browser: its subscription keys, and the decryption of what it receives (RFC 8291, receiver
/// side, written independently of the sender).
struct Device {
    secret: SecretKey,
    auth: [u8; 16],
}

fn hmac(key: &[u8], parts: &[&[u8]]) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).unwrap();
    for p in parts {
        mac.update(p);
    }
    mac.finalize().into_bytes().to_vec()
}

fn expand(salt: &[u8], ikm: &[u8], info: &[u8], len: usize) -> Vec<u8> {
    let prk = hmac(salt, &[ikm]);
    hmac(&prk, &[info, &[1]])[..len].to_vec()
}

impl Device {
    fn new() -> Self {
        let mut auth = [0; 16];
        OsRng.fill_bytes(&mut auth);
        Self {
            secret: SecretKey::random(&mut OsRng),
            auth,
        }
    }

    fn public(&self) -> Vec<u8> {
        self.secret.public_key().to_sec1_bytes().to_vec()
    }

    fn decrypt(&self, body: &[u8]) -> Vec<u8> {
        let salt = &body[..16];
        assert_eq!(u32::from_be_bytes(body[16..20].try_into().unwrap()), 4096);
        let idlen = usize::from(body[20]);
        assert_eq!(idlen, 65);
        let as_public = &body[21..21 + idlen];
        let cipher = &body[21 + idlen..];
        let sender = PublicKey::from_sec1_bytes(as_public).unwrap();
        let shared = (sender.to_projective() * *self.secret.to_nonzero_scalar()).to_affine();
        let shared = p256::elliptic_curve::point::AffineCoordinates::x(&shared);
        let mut info = b"WebPush: info\0".to_vec();
        info.extend_from_slice(&self.public());
        info.extend_from_slice(as_public);
        let ikm = expand(&self.auth, &shared, &info, 32);
        let cek = expand(salt, &ikm, b"Content-Encoding: aes128gcm\0", 16);
        let nonce = expand(salt, &ikm, b"Content-Encoding: nonce\0", 12);
        let key = LessSafeKey::new(UnboundKey::new(&AES_128_GCM, &cek).unwrap());
        let mut buf = cipher.to_vec();
        let plain = key
            .open_in_place(
                Nonce::try_assume_unique_for_key(&nonce).unwrap(),
                Aad::empty(),
                &mut buf,
            )
            .unwrap();
        assert_eq!(*plain.last().unwrap(), 2, "the last record's delimiter");
        plain[..plain.len() - 1].to_vec()
    }
}

fn new_sub(endpoint: String, device: &Device, key: &VapidKey) -> NewSubscription {
    NewSubscription {
        endpoint,
        p256dh: device.public(),
        auth: device.auth.to_vec(),
        user_agent: Some("Firefox on Linux".to_owned()),
        vapid_public_key: key.public_key.clone(),
    }
}

/// Checks the VAPID header: a valid ES256 signature by `key`, for the endpoint's origin.
fn verify_vapid(hit: &Hit, key: &VapidKey, audience: &str, now: i64) {
    let value = hit.headers["authorization"].to_str().unwrap();
    let rest = value.strip_prefix("vapid t=").expect("a vapid header");
    let (jwt, k) = rest.split_once(", k=").expect("a k parameter");
    assert_eq!(B64.decode(k).unwrap(), key.public_key);
    let parts: Vec<&str> = jwt.split('.').collect();
    assert_eq!(parts.len(), 3);
    let header: serde_json::Value = serde_json::from_slice(&B64.decode(parts[0]).unwrap()).unwrap();
    assert_eq!(header, serde_json::json!({"typ": "JWT", "alg": "ES256"}));
    let claims: serde_json::Value = serde_json::from_slice(&B64.decode(parts[1]).unwrap()).unwrap();
    assert_eq!(claims["aud"], audience);
    let exp = claims["exp"].as_i64().unwrap();
    assert!(
        exp > now && exp <= now + 24 * 3600,
        "exp {exp} for now {now}"
    );
    assert!(claims["sub"].as_str().unwrap().starts_with("https://"));
    let signature = Signature::from_slice(&B64.decode(parts[2]).unwrap()).unwrap();
    let verifying = VerifyingKey::from_sec1_bytes(&key.public_key).unwrap();
    verifying
        .verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &signature)
        .expect("the signature verifies");
}

// ------------------------------------------------------------------------ direct sender tests

fn sender() -> PushSender {
    PushSender::new(PushPolicy::testing_loopback())
}

fn stored(endpoint: String, device: &Device, key: &VapidKey) -> Subscription {
    Subscription {
        id: Uuid::now_v7(),
        user_id: user(2).as_uuid(),
        endpoint,
        p256dh: device.public(),
        auth: device.auth.to_vec(),
        user_agent: None,
        vapid_key_id: key.id,
        created_at: "2026-11-20T10:00:00Z".parse().unwrap(),
        last_success_at: None,
    }
}

async fn key_of(fx: &Fx) -> VapidKey {
    active_key(&fx.deps).await.unwrap()
}

const SUBJECT: &str = "https://wrapt.example";

#[tokio::test]
async fn a_message_is_encrypted_for_the_device_and_signed_with_vapid() {
    let fake = Fake::start().await;
    let fx = Fx::new().await;
    let key = key_of(&fx).await;
    let device = Device::new();
    let sub = stored(fake.endpoint("a"), &device, &key);
    let payload =
        br#"{"v":1,"title":"Wrapt","body":"New activity in Wrapt","url":"/r/tx:T-1","tag":"x"}"#;
    let now = 1_800_000_000;

    let out = sender().send(&key, &sub, payload, SUBJECT, now).await;
    assert_eq!(out, SendOutcome::Delivered);

    let hits = fake.hits("a");
    assert_eq!(hits.len(), 1);
    let hit = &hits[0];
    assert_eq!(device.decrypt(&hit.body), payload);
    assert_eq!(hit.headers["content-encoding"], "aes128gcm");
    assert_eq!(hit.headers["ttl"], "86400");
    assert_eq!(hit.headers["urgency"], "normal");
    verify_vapid(hit, &key, &format!("https://{}", fake.addr), now);
}

#[tokio::test]
async fn the_push_services_answers_map_to_outcomes() {
    let fake = Fake::start().await;
    let fx = Fx::new().await;
    let key = key_of(&fx).await;
    let device = Device::new();
    for (status, expected) in [
        (201, SendOutcome::Delivered),
        (200, SendOutcome::Delivered),
        (404, SendOutcome::Gone),
        (410, SendOutcome::Gone),
        (429, SendOutcome::Snooze(Duration::from_secs(7))),
        (500, SendOutcome::Transient("status 500".to_owned())),
        (503, SendOutcome::Transient("status 503".to_owned())),
        (400, SendOutcome::Rejected(400)),
        (401, SendOutcome::Rejected(401)),
        (413, SendOutcome::Rejected(413)),
    ] {
        let path = format!("s{status}");
        fake.script(&path, &[status]);
        let sub = stored(fake.endpoint(&path), &device, &key);
        assert_eq!(
            sender().send(&key, &sub, b"{}", SUBJECT, 1).await,
            expected,
            "{status}"
        );
    }
}

#[tokio::test]
async fn a_redirect_is_not_followed() {
    let fake = Fake::start().await;
    let fx = Fx::new().await;
    let key = key_of(&fx).await;
    fake.script("r", &[302]);
    let sub = stored(fake.endpoint("r"), &Device::new(), &key);
    assert_eq!(
        sender().send(&key, &sub, b"{}", SUBJECT, 1).await,
        SendOutcome::Rejected(302)
    );
    assert!(
        fake.hits("trap").is_empty(),
        "the redirect target was never called"
    );
    assert_eq!(fake.all_hits(), 1);
}

struct Fixed(HashMap<String, Vec<IpAddr>>);

#[async_trait]
impl Resolver for Fixed {
    async fn resolve(&self, host: &str, _port: u16) -> std::io::Result<Vec<IpAddr>> {
        self.0
            .get(host)
            .cloned()
            .ok_or_else(|| std::io::Error::other("no such host"))
    }
}

fn strict_with(entries: &[(&str, &[&str])]) -> PushSender {
    let map = entries
        .iter()
        .map(|(host, ips)| {
            (
                (*host).to_owned(),
                ips.iter().map(|ip| ip.parse().unwrap()).collect(),
            )
        })
        .collect();
    PushSender::with_resolver(PushPolicy::strict(), Arc::new(Fixed(map)))
}

#[tokio::test]
async fn refused_destinations_are_never_called() {
    let fake = Fake::start().await;
    let fx = Fx::new().await;
    let key = key_of(&fx).await;
    let device = Device::new();
    // Names that resolve to each refused class, one that mixes a public and a private address,
    // and the forms refused before any lookup.
    let sender = strict_with(&[
        ("loopback.example", &["127.0.0.1"]),
        ("private.example", &["10.0.0.5"]),
        ("private2.example", &["192.168.1.10"]),
        ("private3.example", &["172.16.4.4"]),
        ("linklocal.example", &["169.254.1.1"]),
        ("metadata.example", &["169.254.169.254"]),
        ("metadata6.example", &["fd00:ec2::254"]),
        ("ula.example", &["fd12:3456::1"]),
        ("v6loop.example", &["::1"]),
        ("v6link.example", &["fe80::1"]),
        ("mapped.example", &["::ffff:10.0.0.1"]),
        ("bench.example", &["2001:2::1"]),
        ("mixed.example", &["93.184.216.34", "10.0.0.9"]),
    ]);
    for host in [
        "loopback",
        "private",
        "private2",
        "private3",
        "linklocal",
        "metadata",
        "metadata6",
        "ula",
        "v6loop",
        "v6link",
        "mapped",
        "bench",
        "mixed",
    ] {
        let sub = stored(format!("https://{host}.example/send"), &device, &key);
        assert_eq!(
            sender.send(&key, &sub, b"{}", SUBJECT, 1).await,
            SendOutcome::Refused("address"),
            "{host}"
        );
    }
    for endpoint in [
        "http://push.example/x".to_owned(),
        "https://user:pw@push.example/x".to_owned(),
        "https://127.0.0.1/x".to_owned(),
        "https://[::1]/x".to_owned(),
        "https://169.254.169.254/latest/meta-data".to_owned(),
        "https://push.example:8443/x".to_owned(),
        // The fake's real address, as an IP literal: the strict policy still refuses it.
        fake.endpoint("literal"),
    ] {
        let sub = stored(endpoint.clone(), &device, &key);
        assert_eq!(
            sender.send(&key, &sub, b"{}", SUBJECT, 1).await,
            SendOutcome::Refused("endpoint"),
            "{endpoint}"
        );
    }
    // A name that does not resolve is a transient failure, not a refusal.
    let sub = stored("https://nowhere.example/x".to_owned(), &device, &key);
    assert!(matches!(
        sender.send(&key, &sub, b"{}", SUBJECT, 1).await,
        SendOutcome::Transient(_)
    ));
    assert_eq!(fake.all_hits(), 0, "nothing reached the loopback service");
}

// ------------------------------------------------------------------ consumer and worker tests

const GENERIC: &str = "New activity in Wrapt";

struct World {
    fx: Fx,
    fake: Fake,
    key: VapidKey,
    devices: Vec<Device>,
}

/// User 2 has push on and one device per name; each endpoint's path is the name.
async fn world(names: &[&str]) -> World {
    let fx = Fx::new().await;
    let fake = Fake::start().await;
    let key = key_of(&fx).await;
    let mut devices = Vec::new();
    for name in names {
        let device = Device::new();
        upsert(
            &fx.deps,
            user(2),
            new_sub(fake.endpoint(name), &device, &key),
        )
        .await
        .unwrap();
        devices.push(device);
    }
    set_push_enabled(&fx.deps, user(2), true).await.unwrap();
    World {
        fx,
        fake,
        key,
        devices,
    }
}

async fn raise(fx: &Fx, title: &str) -> Uuid {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(300);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let subject = fx.entity(&format!("T-{n}")).await;
    raise_for(fx, 2, ASSIGNED, Some(&subject), title)
        .await
        .parse()
        .unwrap()
}

async fn run(fx: &Fx) {
    drain_until_idle(&fx.jobs, &fx.deps.db, DrainOptions::new())
        .await
        .unwrap();
}

async fn run_through(fx: &Fx) {
    drain_until_idle(
        &fx.jobs,
        &fx.deps.db,
        DrainOptions::new().with_clock(fx.clock.clone()),
    )
    .await
    .unwrap();
}

async fn push_jobs(fx: &Fx) -> Vec<wrapt_jobs::JobRow> {
    jobs_of_kind(&fx.jobs, &fx.deps.db, "shell.push")
        .await
        .unwrap()
}

async fn subs(fx: &Fx) -> Vec<Subscription> {
    list_subscriptions(&fx.deps, user(2)).await.unwrap()
}

#[tokio::test]
async fn a_new_notification_reaches_a_fresh_users_device_through_the_consumer_and_the_worker() {
    let w = world(&["a"]).await;
    let fx = &w.fx;
    let item = raise(fx, "Churn of Fictional Corp").await;
    fx.drain().await;

    let jobs = push_jobs(fx).await;
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].queue, "push");
    let sub = subs(fx).await.remove(0);
    assert_eq!(
        jobs[0].unique_key.as_deref(),
        Some(format!("shell.push:{item}:{}", sub.id).as_str())
    );
    assert!(
        w.fake.hits("a").is_empty(),
        "nothing is sent before the worker runs"
    );
    assert!(sub.last_success_at.is_none());

    run(fx).await;
    let hits = w.fake.hits("a");
    assert_eq!(hits.len(), 1);
    let payload: serde_json::Value =
        serde_json::from_slice(&w.devices[0].decrypt(&hits[0].body)).unwrap();
    assert_eq!(payload["body"], GENERIC);
    assert_eq!(payload["title"], "Wrapt");
    assert_eq!(payload["v"], 1);
    assert!(
        payload["url"].as_str().unwrap().starts_with("/r/"),
        "{payload}"
    );
    assert!(!payload.to_string().contains("Fictional"), "{payload}");
    verify_vapid(
        &hits[0],
        &w.key,
        &format!("https://{}", w.fake.addr),
        fx.now().as_jiff().as_second(),
    );
    assert_eq!(push_jobs(fx).await[0].state, JobState::Completed);
    assert_eq!(
        subs(fx).await[0].last_success_at,
        Some(fx.now()),
        "a 201 records the success"
    );
}

#[tokio::test]
async fn no_job_without_the_opt_in_or_when_the_push_channel_is_off_for_the_type() {
    // No opt-in: no push channel, no job.
    let fx = Fx::new().await;
    let fake = Fake::start().await;
    let key = key_of(&fx).await;
    upsert(
        &fx.deps,
        user(2),
        new_sub(fake.endpoint("a"), &Device::new(), &key),
    )
    .await
    .unwrap();
    raise(&fx, "one").await;
    fx.drain().await;
    run(&fx).await;
    assert!(push_jobs(&fx).await.is_empty());
    assert_eq!(fake.all_hits(), 0);

    // Opt-in with an explicit per-type override off: still none.
    set_push_enabled(&fx.deps, user(2), true).await.unwrap();
    sqlx::query(
        "INSERT INTO shell.notification_pref (user_id, type_or_class, channel, enabled) \
         VALUES ($1, $2, 'push', false)",
    )
    .bind(user(2).as_uuid())
    .bind(ASSIGNED)
    .execute(fx.test.admin())
    .await
    .unwrap();
    raise(&fx, "two").await;
    fx.drain().await;
    run(&fx).await;
    assert!(push_jobs(&fx).await.is_empty());
    assert_eq!(fake.all_hits(), 0);
}

#[tokio::test]
async fn a_channel_switched_off_after_the_fan_out_sends_nothing() {
    let w = world(&["a"]).await;
    raise(&w.fx, "one").await;
    w.fx.drain().await;
    assert_eq!(push_jobs(&w.fx).await.len(), 1);
    set_push_enabled(&w.fx.deps, user(2), false).await.unwrap();
    run(&w.fx).await;
    assert_eq!(w.fake.all_hits(), 0);
    assert_eq!(push_jobs(&w.fx).await[0].state, JobState::Completed);
}

#[tokio::test]
async fn a_gone_subscription_is_deleted_and_the_others_are_kept() {
    for status in [404, 410] {
        let w = world(&["gone", "live"]).await;
        w.fake.script("gone", &[status]);
        raise(&w.fx, "one").await;
        w.fx.drain().await;
        run(&w.fx).await;
        let left = subs(&w.fx).await;
        assert_eq!(left.len(), 1, "{status}");
        assert!(left[0].endpoint.ends_with("/live"));
        assert!(left[0].last_success_at.is_some());
        assert!(
            push_jobs(&w.fx)
                .await
                .iter()
                .all(|j| j.state == JobState::Completed)
        );
    }
}

#[tokio::test]
async fn too_many_requests_snoozes_without_using_an_attempt() {
    let w = world(&["a"]).await;
    w.fake.script("a", &[429]);
    raise(&w.fx, "one").await;
    w.fx.drain().await;
    run(&w.fx).await;
    let job = push_jobs(&w.fx).await.remove(0);
    assert_eq!(w.fake.hits("a").len(), 1);
    assert_eq!(job.state, JobState::Available, "snoozed, not failed");
    assert_eq!(job.attempt, 0, "a snooze uses no attempt");
    let wait = job.run_at.as_jiff().duration_since(w.fx.now().as_jiff());
    assert_eq!(wait.as_secs(), 7, "Retry-After");
    assert!(subs(&w.fx).await[0].last_success_at.is_none());

    run_through(&w.fx).await;
    assert_eq!(w.fake.hits("a").len(), 2);
    assert!(subs(&w.fx).await[0].last_success_at.is_some());
}

#[tokio::test]
async fn a_server_error_is_retried_and_a_rejection_is_not() {
    let w = world(&["flaky", "bad"]).await;
    w.fake.script("flaky", &[503, 500]);
    w.fake.script("bad", &[400]);
    raise(&w.fx, "one").await;
    w.fx.drain().await;
    run(&w.fx).await;
    let jobs = push_jobs(&w.fx).await;
    let flaky = jobs
        .iter()
        .find(|j| j.state == JobState::Retryable)
        .expect("a retry is waiting");
    assert_eq!(flaky.attempt, 1);
    run_through(&w.fx).await;
    assert_eq!(w.fake.hits("flaky").len(), 3, "503, 500, then 201");
    assert_eq!(w.fake.hits("bad").len(), 1, "a 400 is not retried");
    let jobs = push_jobs(&w.fx).await;
    assert!(
        jobs.iter().all(|j| j.state == JobState::Completed),
        "{jobs:?}"
    );
    let left = subs(&w.fx).await;
    assert_eq!(
        left.len(),
        2,
        "a rejection does not delete the subscription"
    );
}

#[tokio::test]
async fn a_retry_reaches_only_the_device_that_failed_and_a_replay_sends_nothing_again() {
    let w = world(&["a", "b"]).await;
    w.fake.script("b", &[503, 201]);
    raise(&w.fx, "one").await;
    w.fx.drain().await;
    run(&w.fx).await;
    assert_eq!(w.fake.hits("a").len(), 1, "A got it");
    assert_eq!(w.fake.hits("b").len(), 1, "B failed with 503");

    run_through(&w.fx).await;
    assert_eq!(w.fake.hits("a").len(), 1, "the retry did not reach A again");
    assert_eq!(w.fake.hits("b").len(), 2, "the retry reached B");
    assert!(
        subs(&w.fx)
            .await
            .iter()
            .all(|s| s.last_success_at.is_some())
    );

    // The consumer sees the event again (a replay): no second job, no second push.
    w.fx.replay("shell.push").await;
    run_through(&w.fx).await;
    assert_eq!(w.fake.hits("a").len(), 1, "a replay does not resend to A");
    assert_eq!(w.fake.hits("b").len(), 2, "nor to B");
    assert_eq!(push_jobs(&w.fx).await.len(), 2);
}

#[tokio::test]
async fn a_recipient_who_cannot_read_the_item_gets_no_push() {
    let w = world(&["a"]).await;
    let subject = w.fx.entity("T-205").await;
    raise_for(&w.fx, 2, ASSIGNED, Some(&subject), "secret").await;
    w.fx.restrict(&subject, &[user(3)]).await;
    w.fx.drain().await;
    run(&w.fx).await;
    assert_eq!(w.fake.all_hits(), 0);
    assert!(
        get_subscription(&w.fx.deps, subs(&w.fx).await[0].id)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn the_channel_sends_to_every_device_and_reports_a_transient_failure() {
    use wrapt_shell::push::WebPushChannel;
    use wrapt_shell::{DeliveryChannel, DeliveryError, Notice};
    let w = world(&["a", "b"]).await;
    w.fake.script("b", &[503]);
    let item = raise(&w.fx, "one").await;
    let channel = WebPushChannel::new(
        w.fx.deps.clone(),
        Arc::new(PushSender::new(PushPolicy::testing_loopback())),
    );
    assert_eq!(channel.channel(), wrapt_shell_api::Channel::Push);
    let notice = Notice {
        item_id: item,
        type_id: ASSIGNED.to_owned(),
        class: wrapt_shell_api::InboxClass::Assignment,
    };
    let out = channel
        .deliver(&w.fx.system_ctx(), user(2), std::slice::from_ref(&notice))
        .await;
    assert!(matches!(out, Err(DeliveryError::Transient(_))), "{out:?}");
    assert_eq!(w.fake.hits("a").len(), 1);
    assert_eq!(w.fake.hits("b").len(), 1);
    let out = channel
        .deliver(&w.fx.system_ctx(), user(2), &[notice])
        .await
        .unwrap();
    assert_eq!(out.items, 1);
}
