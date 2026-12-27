//! Runners follow the move (OV4g Group D, plan D5): the target states which way
//! runners work with it in `hello`, the checks show whether paired runners can follow, and the
//! moved server tells a paired runner where Wrapt went once the new server acknowledged the commit,
//! then the runner dials the new server and its hub accepts it.

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::json;
use uuid::Uuid;
use wrapt_core::time::Clock as _;
use wrapt_relocation_api::protocol::RunnerLinksV1;
use wrapt_relocation_api::target_env;
use wrapt_runner_pairing::{MachineKey, Metadata, PairingToken, canonical_json, sign_claim};

use crate::rig::Rig;
use crate::support::{body_json, send};
use crate::tgt::Target;

/// The seat key both sides of a move use in these tests: base64 of 32 bytes. The link key is
/// sealed under it, and it travels with the bundle.
pub fn seat_key() -> String {
    crate::mv::seat_key(7)
}

/// What a source with paired runners needs to make pairing tokens and to seal its link key.
pub fn source_settings() -> Vec<(String, String)> {
    [
        ("WRAPT__THREADS__SEAT_KEY", seat_key()),
        (
            "WRAPT__SERVER__SANDBOX_LISTEN",
            "127.0.0.1:18082".to_owned(),
        ),
        (
            "WRAPT__THREADS__PAIRING__CORE_URL",
            "http://127.0.0.1:18080".to_owned(),
        ),
        (
            "WRAPT__THREADS__PAIRING__RUNNER_BINARY_URL",
            "https://downloads.wrapt.example/wrapt-sandbox".to_owned(),
        ),
        (
            "WRAPT__THREADS__PAIRING__RUNNER_BINARY_SHA256",
            "a".repeat(64),
        ),
        (
            "WRAPT__THREADS__PAIRING__THREAD_IMAGE",
            format!("registry.example/wrapt/thread@sha256:{}", "b".repeat(64)),
        ),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect()
}

pub fn borrowed(settings: &[(String, String)]) -> Vec<(&str, &str)> {
    settings
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect()
}

/// A confirmed pairing on the source: the machine key, the pairing's id and its profile name.
pub struct Paired {
    /// The bearer token the machine got for its account once the pairing was confirmed.
    pub token: String,
    pub key: MachineKey,
    pub id: Uuid,
    pub profile: String,
}

fn metadata() -> Metadata {
    Metadata {
        hostname: "laptop-1.example".to_owned(),
        kind: "docker".to_owned(),
        backend_identity: "docker:3b1f6a52-fictional".to_owned(),
        capabilities: json!({"docker_in_thread": "unprivileged", "isolation": "container"}),
        docker_host: "unix:///var/run/docker.sock".to_owned(),
        k8s: None,
        link: Some(vec![1, 2]),
    }
}

/// Pairs a machine with the source through the real routes: an administrator makes a token, the
/// machine claims it on the sandbox listener, the administrator confirms the fingerprint. Then the
/// pairing is a `wrapt_dials` one at `address`, as an administrator who typed it would leave it.
pub async fn pair(rig: &Rig, name: &str, address: Option<std::net::SocketAddr>) -> Paired {
    let (status, token) = rig
        .post(
            "/api/v1/admin/runner-pairing-tokens",
            Some(json!({"name": name})),
        )
        .await;
    assert_eq!(status, 201, "{token}");
    let token = PairingToken::parse(token["token"].as_str().unwrap()).unwrap();
    let key = MachineKey::generate().unwrap();
    let now = rig.w.t.clock.now().as_jiff().as_second();
    let body = sign_claim(&key, &token, &canonical_json(&metadata()), now);
    let mut request = Request::builder()
        .method("POST")
        .uri("/api/internal/runner-pairing/v1/claim")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap();
    request
        .extensions_mut()
        .insert(axum::extract::ConnectInfo(std::net::SocketAddr::new(
            "198.51.100.7".parse().unwrap(),
            40_000,
        )));
    let sandbox = wrapt_app::http::sandbox_app(&rig.w.t.app).unwrap();
    let response = send(&sandbox, request, None).await;
    assert_eq!(response.status(), 200);
    let claimed = body_json(response).await;
    let id: Uuid = claimed["pairing_id"].as_str().unwrap().parse().unwrap();
    let (status, confirmed) = rig
        .post(
            &format!("/api/v1/admin/runner-pairings/{id}:confirm"),
            Some(json!({"fingerprint": key.fingerprint()})),
        )
        .await;
    assert_eq!(status, 200, "{confirmed}");
    // The confirmed machine asks for its account token, as the runner agent does.
    let status = wrapt_runner_pairing::sign_status(&key, &id.to_string(), now);
    let mut request = Request::builder()
        .method("POST")
        .uri("/api/internal/runner-pairing/v1/status")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::to_vec(&status).unwrap()))
        .unwrap();
    request
        .extensions_mut()
        .insert(axum::extract::ConnectInfo(std::net::SocketAddr::new(
            "198.51.100.7".parse().unwrap(),
            40_000,
        )));
    let response = send(&sandbox, request, None).await;
    assert_eq!(response.status(), 200);
    let token = body_json(response).await["token"]
        .as_str()
        .expect("a confirmed machine gets its token")
        .to_owned();
    let profile: String =
        sqlx::query_scalar("SELECT profile FROM threads.runner_pairing WHERE id = $1")
            .bind(id)
            .fetch_one(rig.w.t.test.admin())
            .await
            .unwrap();
    if let Some(address) = address {
        sqlx::query(
            "UPDATE threads.runner_pairing
                SET link_direction = 'wrapt_dials', link_address = $2 WHERE id = $1",
        )
        .bind(id)
        .bind(address.to_string())
        .execute(rig.w.t.test.admin())
        .await
        .unwrap();
    }
    Paired {
        token,
        key,
        id,
        profile,
    }
}

/// What the pairing's moved columns say.
pub async fn acknowledged(rig: &Rig, id: Uuid) -> Option<String> {
    sqlx::query_scalar("SELECT moved_to FROM threads.runner_pairing WHERE id = $1")
        .bind(id)
        .fetch_one(rig.w.t.test.admin())
        .await
        .unwrap()
}

/// Records the runner's acknowledgement the way the notifier does.
pub async fn acknowledge(rig: &Rig, id: Uuid) {
    sqlx::query(
        "UPDATE threads.runner_pairing SET moved_acked_at = now(), moved_to = 'https://new.example'
          WHERE id = $1",
    )
    .bind(id)
    .execute(rig.w.t.test.admin())
    .await
    .unwrap();
}

/// The settings of a generated server that accepts runner links, as `wrapt server up
/// --runner-links` writes them.
pub fn runner_settings(public: &str) -> Vec<(String, String)> {
    target_env(public)
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect()
}

async fn links_of(t: &Target) -> Option<RunnerLinksV1> {
    t.connect().await.facts.runner_links
}

#[tokio::test]
async fn hello_says_wrapt_dials_for_a_server_without_runner_links_and_runner_dials_with_them() {
    // A pasted server with no stable address and no sandbox listener.
    let plain = Target::new().await;
    let links = links_of(&plain).await.expect("the target always says");
    assert_eq!(links.direction, RunnerLinksV1::WRAPT_DIALS);
    assert_eq!(links.address, None);

    // A generated one: the settings `--runner-links` writes.
    let settings = runner_settings("https://wrapt.example.com/");
    let pairs: Vec<(&str, &str)> = settings
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let generated = Target::with(&pairs).await;
    let links = links_of(&generated).await.expect("the target says");
    assert_eq!(links.direction, RunnerLinksV1::RUNNER_DIALS);
    assert_eq!(links.address.as_deref(), Some("https://wrapt.example.com"));

    // An address without the sandbox listener cannot run the hub: it stays wrapt_dials.
    let only_address = Target::with(&[(
        "WRAPT__THREADS__PAIRING__CORE_URL",
        "https://wrapt.example.com",
    )])
    .await;
    let links = links_of(&only_address).await.expect("the target says");
    assert_eq!(links.direction, RunnerLinksV1::WRAPT_DIALS);
}

// ---- the machine end ----

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use wrapt_relocation_api::protocol::TargetFactsV1;
use wrapt_runner_link::moved::{RunnerStarted, runner_start_or_moved};
use wrapt_runner_link::{
    AcceptedState, HANDSHAKE_TIMEOUT, LinkKey, MovedNotice, PeerKey, Preface, RunnerLink,
    StreamKind, client_config, runner_start, server_config_pinned, tls_accept, tls_connect,
    upgrade_dial,
};
use wrapt_threads::runner::link::moved::MovedTiming;

fn link_key_of(key: &MachineKey) -> LinkKey {
    LinkKey::from_pkcs8_der(&key.to_pkcs8_der()).unwrap()
}

fn preface(p: &Paired) -> Preface {
    Preface {
        versions: vec![1, 2],
        agent: "wrapt-sandbox-test".to_owned(),
        pairing: p.id.to_string(),
    }
}

/// Wrapt's link key as the machines pin it: the source creates it as the hub would.
pub async fn wrapt_peer(rig: &Rig) -> PeerKey {
    use wrapt_threads::seats::{AesSeatSecrets, SeatSecrets};
    let bytes: [u8; 32] = [7; 32];
    let seats: Arc<dyn SeatSecrets> = Arc::new(AesSeatSecrets::new(Some(bytes)));
    let platform = &rig.w.t.app.platform;
    let key =
        wrapt_threads::runner::link_key::load_or_create_with(&platform.db, &seats, &platform.clock)
            .await
            .unwrap();
    key.key().public_key()
}

/// A machine that Wrapt dials: a pinned TLS listener on loopback. Each connection that is told
/// `moved` is recorded and acknowledged.
pub struct MachineEnd {
    pub told: Arc<Mutex<Vec<MovedNotice>>>,
    task: JoinHandle<()>,
}

impl MachineEnd {
    pub fn serve(listener: TcpListener, p: &Paired, wrapt: PeerKey) -> Self {
        let told: Arc<Mutex<Vec<MovedNotice>>> = Arc::default();
        let config = server_config_pinned(&link_key_of(&p.key), wrapt).unwrap();
        let hello = preface(p);
        let seen = told.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = listener.accept().await else {
                    return;
                };
                let (config, hello, seen) = (config.clone(), hello.clone(), seen.clone());
                tokio::spawn(async move {
                    let Ok((tls, _)) = tls_accept(tcp, config).await else {
                        return;
                    };
                    if let Ok(RunnerStarted::Moved(pending)) =
                        runner_start_or_moved(tls, &hello).await
                    {
                        seen.lock().unwrap().push(pending.notice().clone());
                        let _ = pending.ack().await;
                    }
                });
            }
        });
        Self { told, task }
    }

    /// Waits until the machine was told, up to a fixed number of looks.
    pub async fn wait_told(&self) -> MovedNotice {
        for _ in 0..400 {
            if let Some(n) = self.told.lock().unwrap().first().cloned() {
                return n;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the machine was never told that Wrapt moved");
    }

    pub fn told_count(&self) -> usize {
        self.told.lock().unwrap().len()
    }
}

impl Drop for MachineEnd {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// What the machine does after it persisted the new address: dials the new server's upgrade
/// route until it is accepted (the new server may still be starting).
pub async fn dial_new(to: &str, p: &Paired, wrapt: PeerKey) -> (RunnerLink, AcceptedState) {
    for _ in 0..100 {
        if let Ok(upgraded) = upgrade_dial(to).await
            && let Ok(tls) = tls_connect(
                upgraded,
                client_config(&link_key_of(&p.key), wrapt.clone()).unwrap(),
                HANDSHAKE_TIMEOUT,
            )
            .await
            && let Ok((link, _, state)) = runner_start(tls, &preface(p)).await
        {
            return (link, state);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the new server never accepted the runner");
}

/// One HTTP request over a stream of the link; returns the status and the body.
pub async fn over_link(link: &RunnerLink, kind: StreamKind, request: &str) -> (u16, String) {
    let mut stream = link.open(kind).await.expect("the stream opens");
    stream.write_all(request.as_bytes()).await.unwrap();
    stream.flush().await.unwrap();
    let mut out = Vec::new();
    tokio::time::timeout(Duration::from_secs(20), async {
        let mut buf = [0u8; 4096];
        loop {
            let n = stream.read(&mut buf).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
            let text = String::from_utf8_lossy(&out);
            if let Some((head, body)) = text.split_once("\r\n\r\n") {
                let want = head
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                    })
                    .unwrap_or(0);
                if body.len() >= want {
                    break;
                }
            }
        }
    })
    .await
    .expect("the answer arrives");
    let text = String::from_utf8_lossy(&out).to_string();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let body = text
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.to_owned())
        .unwrap_or_default();
    (status, body)
}

/// The retry schedule of the notifier in these tests: milliseconds.
pub fn fast() -> MovedTiming {
    MovedTiming {
        base: Duration::from_millis(20),
        cap: Duration::from_millis(100),
        scan: Duration::from_millis(20),
    }
}

/// The moved server's follow, with the seat sealing of the source.
pub fn follow() -> wrapt_app::relocation::follow::Follow {
    use wrapt_threads::seats::{AesSeatSecrets, SeatSecrets};
    let seats: Arc<dyn SeatSecrets> = Arc::new(AesSeatSecrets::new(Some([7u8; 32])));
    wrapt_app::relocation::follow::Follow::new(Some(seats), fast(), Duration::from_millis(50))
}

/// The facts the source stored about the target.
pub async fn stored_links(rig: &Rig) -> Option<RunnerLinksV1> {
    let facts: serde_json::Value = sqlx::query_scalar(
        "SELECT target_facts FROM relocation.attempt ORDER BY created_at DESC LIMIT 1",
    )
    .fetch_one(rig.w.t.test.admin())
    .await
    .unwrap();
    serde_json::from_value::<TargetFactsV1>(facts)
        .unwrap()
        .runner_links
}

const CHECKS: &str = "/api/v1/admin/move/checks";

#[tokio::test]
async fn a_pasted_target_without_runner_links_shows_the_card_and_the_runner_is_told_wrapt_dials() {
    let Some(bin) = crate::mv::pg_bin() else {
        return;
    };
    let settings = source_settings();
    let rig = Rig::with(&bin, &borrowed(&settings), &[]).await;
    let wrapt = wrapt_peer(&rig).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let runner = pair(&rig, "laptop-1", Some(address)).await;
    let machine = MachineEnd::serve(listener, &runner, wrapt);

    // Connected, before Start: the checks carry the information card, and it never blocks.
    rig.connect().await;
    let (status, checks) = rig.get(CHECKS).await;
    assert_eq!(status, 200, "{checks}");
    assert_eq!(checks["runners"]["follow"], false, "{checks}");
    assert_eq!(
        checks["runners"]["reason"],
        "target_does_not_accept_runners"
    );
    assert_eq!(checks["runners"]["runners"][0]["name"], runner.profile);
    assert_eq!(checks["runners"]["runners"][0]["direction"], "wrapt_dials");
    assert_eq!(
        checks["passes"], true,
        "the card is information only: {checks}"
    );
    // The target said wrapt_dials (it has no runner settings); the source keeps it.
    assert_eq!(stored_links(&rig).await.unwrap().direction, "wrapt_dials");

    let (status, body) = rig.post("/api/v1/admin/move:start", None).await;
    assert_eq!(status, 200, "{body}");
    rig.until(&["ready"]).await;
    let follow = follow();
    *rig.faults.block.lock().unwrap() = Some(":commit".to_owned());
    let moved = rig.switch(true).await;
    assert_eq!(moved["moved"]["commit_acked"], false);
    let stop = rig.start_moved_tasks_following(follow.clone());
    // Nothing is told while the commit is not acknowledged: a `move reopen` could still
    // take Wrapt back.
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(machine.told_count(), 0);
    assert_eq!(follow.attempts().await, 0);

    *rig.faults.block.lock().unwrap() = None;
    let notice = machine.wait_told().await;
    assert_eq!(notice.to, rig.target_origin());
    assert_eq!(
        notice.direction,
        wrapt_runner_link::MovedDirection::WraptDials
    );
    for _ in 0..200 {
        if acknowledged(&rig, runner.id).await.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        acknowledged(&rig, runner.id).await.as_deref(),
        Some(rig.target_origin().as_str())
    );
    stop.cancel();
}

#[tokio::test]
async fn without_paired_runners_the_checks_have_no_runners_card() {
    let Some(bin) = crate::mv::pg_bin() else {
        return;
    };
    let rig = Rig::new(&bin).await;
    rig.connect().await;
    let (status, checks) = rig.get(CHECKS).await;
    assert_eq!(status, 200, "{checks}");
    assert!(checks.get("runners").is_none(), "{checks}");
}

// ---- the whole follow ----

use crate::support::MAYA;
use crate::support::realtime::{free_addr, wait_for, wait_ready};
use tokio_util::sync::CancellationToken;
use wrapt_app::cli::{ServeOptions, serve_with};

/// Serves `app` while `check` runs. A server that stops by itself fails the test with its reason.
pub async fn serve_checked<F, Fut>(app: &wrapt_app::App, listen: SocketAddr, check: F)
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let token = CancellationToken::new();
    let mut server = Box::pin(serve_with(
        app,
        ServeOptions {
            with_worker: false,
            drain_grace: Duration::from_secs(2),
        },
        token.clone(),
    ));
    let client = async {
        wait_for(listen).await;
        wait_ready(listen).await;
        check().await;
    };
    tokio::pin!(client);
    tokio::select! {
        result = &mut server => panic!("the server stopped by itself: {result:?}"),
        () = &mut client => {}
    }
    token.cancel();
    server.await.unwrap();
}

async fn commit_acked(rig: &Rig) -> bool {
    sqlx::query_scalar("SELECT commit_acked_at IS NOT NULL FROM relocation.instance")
        .fetch_one(rig.w.t.test.admin())
        .await
        .unwrap()
}

async fn thread_status(rig: &Rig, key: &str) -> String {
    sqlx::query_scalar("SELECT status FROM threads.thread WHERE number = $1")
        .bind(key.trim_start_matches("TH-").parse::<i64>().unwrap())
        .fetch_one(rig.dst_or_source_admin())
        .await
        .unwrap()
}

impl Rig {
    fn dst_or_source_admin(&self) -> &sqlx::PgPool {
        self.w.t.test.admin()
    }
}

/// `GET /api/internal/sandbox/commands` the way the runner agent sends it over the link's
/// `/control` stream: the account's bearer token and a proof signed with the machine key.
async fn poll_commands(
    link: &RunnerLink,
    p: &Paired,
    host: &str,
    now: i64,
) -> (u16, serde_json::Value) {
    let path = format!("/api/internal/sandbox/commands?runner={}", p.profile);
    let proof = wrapt_runner_pairing::sign_proof(&p.key, "GET", &path, now);
    let request = format!(
        "GET {path} HTTP/1.1\r\nhost: {host}\r\nauthorization: Bearer {}\r\nwrapt-runner-proof: {proof}\r\nconnection: close\r\n\r\n",
        p.token
    );
    let (status, body) = over_link(link, StreamKind::Control, &request).await;
    (
        status,
        serde_json::from_str(&body).unwrap_or(serde_json::Value::Null),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn a_paired_runner_follows_the_move_and_the_resumed_thread_reaches_it_over_the_new_link() {
    let Some(bin) = crate::mv::pg_bin() else {
        return;
    };
    // The new server: the settings `wrapt server up --runner-links` writes, with its public
    // address on loopback. The sandbox listener takes a free port (8081 is shared by every test
    // machine) and is also the address runners dial.
    let sandbox = free_addr();
    let listen = free_addr();
    let public = format!("http://{sandbox}");
    let mut target: Vec<(String, String)> = runner_settings(&public);
    for (k, v) in &mut target {
        if k == "WRAPT__SERVER__SANDBOX_LISTEN" {
            *v = sandbox.to_string();
        }
    }
    target.push(("WRAPT__SERVER__LISTEN".to_owned(), listen.to_string()));
    target.push(("WRAPT__IDENTITY__PUBLIC_ORIGIN".to_owned(), public.clone()));
    target.push(("WRAPT__HTTP__APP_ORIGIN".to_owned(), public.clone()));
    // No seat key on the new server: the bundle carries the source's.
    let dst = crate::mv::Dst::new(&bin, &borrowed(&target)).await;
    let settings = source_settings();
    let mut rig = Rig::over(&bin, &borrowed(&settings), dst).await;

    // The source: a confirmed `wrapt_dials` runner with a machine end on loopback and the real
    // link key, and a thread on its profile.
    let wrapt = wrapt_peer(&rig).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let runner = pair(&rig, "laptop-1", Some(address)).await;
    let machine = MachineEnd::serve(listener, &runner, wrapt.clone());
    let (status, enabled) = rig
        .post(
            &format!("/api/v1/admin/runners/{}:enable", runner.profile),
            Some(json!({"acknowledge": true})),
        )
        .await;
    assert_eq!(status, 200, "{enabled}");
    // A seat held by Maya, through the pool's own routes (a fictional credential).
    let (status, bucket) = rig
        .post(
            "/api/v1/threads/pool/buckets",
            Some(json!({"label": "claude-seat-maya", "provider": "anthropic",
                        "sharing": "personal", "holder_id": MAYA.to_string(),
                        "plan": "Claude Max"})),
        )
        .await;
    assert_eq!(status, 201, "{bucket}");
    let (status, set) = rig
        .post(
            &format!(
                "/api/v1/threads/pool/buckets/{}/credential",
                bucket["id"].as_str().unwrap()
            ),
            Some(json!({"credential_type": "claude_oauth_token",
                        "secret": "sk-ant-oat01-fictional-secret-FOLLOW001"})),
        )
        .await;
    assert_eq!(status, 200, "{set}");
    let (status, thread) = rig
        .post(
            "/api/v1/threads",
            Some(json!({"goal": "Fix the build", "project": "default", "runner": runner.profile})),
        )
        .await;
    assert_eq!(status, 201, "{thread}");
    let key = thread["key"].as_str().unwrap().to_owned();

    // The move: the target's hello says runner_dials; the freeze suspends the thread.
    rig.connect().await;
    assert_eq!(stored_links(&rig).await.unwrap().direction, "runner_dials");
    let (status, checks) = rig.get(CHECKS).await;
    assert_eq!(status, 200, "{checks}");
    assert_eq!(checks["runners"]["follow"], true, "{checks}");
    let (status, body) = rig.post("/api/v1/admin/move:start", None).await;
    assert_eq!(status, 200, "{body}");
    rig.until(&["ready"]).await;
    assert_eq!(thread_status(&rig, &key).await, "suspended");

    *rig.faults.block.lock().unwrap() = Some(":commit".to_owned());
    let moved = rig.switch(true).await;
    assert_eq!(moved["moved"]["commit_acked"], false);
    let follow = follow();
    let stop = rig.start_moved_tasks_following(follow.clone());
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(
        machine.told_count(),
        0,
        "nothing is told before the acknowledgement"
    );
    assert_eq!(follow.attempts().await, 0);

    // The new server acknowledges the commit: the moved server tells the runner.
    *rig.faults.block.lock().unwrap() = None;
    let notice = machine.wait_told().await;
    assert_eq!(notice.to, public);
    assert_eq!(
        notice.direction,
        wrapt_runner_link::MovedDirection::RunnerDials
    );
    assert!(commit_acked(&rig).await);
    for _ in 0..200 {
        if acknowledged(&rig, runner.id).await.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        acknowledged(&rig, runner.id).await.as_deref(),
        Some(public.as_str())
    );

    // The new server starts (a restart of what was restored: the key overlay brings the seat
    // key) and serves; its hub accepts the runner that now dials it.
    rig.dst.restart_after_move().await;
    // The test fixture's own module roles (the plan's `fx` modules) get what the startup checks
    // of a served app look for; the restore does not carry role grants.
    for role in ["harness_fx_widgets", "harness_fx_gadgets"] {
        for statement in [
            format!("GRANT USAGE ON SCHEMA jobs TO {role}"),
            format!("GRANT SELECT, INSERT ON jobs.job TO {role}"),
            format!(
                "GRANT INSERT ON jobs.workflow_run, jobs.workflow_step, jobs.workflow_signal TO {role}"
            ),
        ] {
            sqlx::query(sqlx::AssertSqlSafe(statement))
                .execute(rig.dst.t.test.admin())
                .await
                .unwrap();
        }
    }
    let app = &rig.dst.t.app;
    let http = rig.dst.wire.0.lock().unwrap().clone();
    let target_clock = rig.dst.t.clock.clone();
    // Maya signs in at the new server (sessions do not move): a session started in process, as
    // a password sign-in would.
    let session = rig
        .dst
        .t
        .app
        .platform
        .identity
        .start_session(wrapt_identity::StartSession::new(
            MAYA,
            wrapt_identity::SignInMethod::Password,
        ))
        .await
        .unwrap();
    let cookie = session.set_cookie.split(';').next().unwrap().to_owned();
    let csrf = crate::support::authenticate(&rig.dst.t, &cookie)
        .await
        .csrf_token
        .unwrap();
    let resume = |key: &str| {
        Request::builder()
            .method("POST")
            .uri(format!("/api/v1/threads/{key}:resume"))
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, &public)
            .header("x-csrf-token", &csrf)
            .header("idempotency-key", Uuid::now_v7().to_string())
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from("{}"))
            .unwrap()
    };
    Box::pin(serve_checked(app, listen, || async {
        let hub = wrapt_app::modules::threads::start_link_hub(
            app,
            sandbox,
            wrapt_threads::runner::link::LinkOptions::default(),
        )
        .await
        .expect("the new server's link hub starts");
        let (link, state) = dial_new(&notice.to, &runner, wrapt.clone()).await;
        assert_eq!(state, AcceptedState::Confirmed);
        let now = || {
            wrapt_core::time::Clock::now(target_clock.as_ref())
                .as_jiff()
                .as_second()
        };
        // The machine's first poll over the new link: the profile is live again.
        let (status, body) = poll_commands(&link, &runner, &sandbox.to_string(), now()).await;
        assert!(status == 200 || status == 204, "{status} {body}");

        // The owner resumes the suspended thread on the new server through its normal API.
        let response = crate::support::send(&http, resume(&key), None).await;
        let resumed = response.status();
        let body = body_json(response).await;
        assert!(resumed.is_success(), "{resumed} {body}");

        // The sandbox work for that thread reaches the machine end over the new link.
        let mut found = None;
        let mut last = (0, serde_json::Value::Null);
        for _ in 0..40 {
            let (status, body) = poll_commands(&link, &runner, &sandbox.to_string(), now()).await;
            last = (status, body.clone());
            if status == 200
                && let Some(c) = body["commands"]
                    .as_array()
                    .and_then(|all| all.iter().find(|c| c["thread"] == key.as_str()))
            {
                found = Some(c.clone());
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let diag: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
            "SELECT t.status, s.desired, s.state, s.grant_state FROM threads.thread t
             LEFT JOIN threads.sandbox s ON s.thread_id = t.id",
        )
        .fetch_all(rig.dst.t.test.admin())
        .await
        .unwrap_or_default();
        let command = found.unwrap_or_else(|| {
            panic!("the thread's sandbox command did not reach the machine end: {last:?} {diag:?}")
        });
        assert_eq!(command["desired"], "running", "{command}");
        hub.stop().await;
    }))
    .await;
    stop.cancel();
}

/// `GET /api/internal/sandbox/commands` of a control plane that serves `p`'s profile as the lease
/// owner `owner` (a fenced poll), over the link's `/control` stream.
async fn poll_fenced(
    link: &RunnerLink,
    p: &Paired,
    host: &str,
    owner: &str,
    now: i64,
) -> (u16, serde_json::Value) {
    let path = format!(
        "/api/internal/sandbox/commands?runner={}&owner={owner}",
        p.profile
    );
    let proof = wrapt_runner_pairing::sign_proof(&p.key, "GET", &path, now);
    let request = format!(
        "GET {path} HTTP/1.1\r\nhost: {host}\r\nauthorization: Bearer {}\r\nwrapt-runner-proof: {proof}\r\nconnection: close\r\n\r\n",
        p.token
    );
    let (status, body) = over_link(link, StreamKind::Control, &request).await;
    (
        status,
        serde_json::from_str(&body).unwrap_or(serde_json::Value::Null),
    )
}

/// The lease of `profile`: its owner and epoch.
async fn lease_of(pool: &sqlx::PgPool, profile: &str) -> Option<(String, i64)> {
    sqlx::query_as("SELECT owner_id, epoch FROM threads.runner_lease WHERE profile = $1")
        .bind(profile)
        .fetch_optional(pool)
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_restored_copy_renews_the_lease_of_the_owner_that_followed_and_keeps_any_other_owner_out()
 {
    let Some(bin) = crate::mv::pg_bin() else {
        return;
    };
    let sandbox = free_addr();
    let listen = free_addr();
    let public = format!("http://{sandbox}");
    let mut target: Vec<(String, String)> = runner_settings(&public);
    for (k, v) in &mut target {
        if k == "WRAPT__SERVER__SANDBOX_LISTEN" {
            *v = sandbox.to_string();
        }
    }
    target.push(("WRAPT__SERVER__LISTEN".to_owned(), listen.to_string()));
    target.push(("WRAPT__IDENTITY__PUBLIC_ORIGIN".to_owned(), public.clone()));
    target.push(("WRAPT__HTTP__APP_ORIGIN".to_owned(), public.clone()));
    let dst = crate::mv::Dst::new(&bin, &borrowed(&target)).await;
    let settings = source_settings();
    let mut rig = Rig::over(&bin, &borrowed(&settings), dst).await;

    let wrapt = wrapt_peer(&rig).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let runner = pair(&rig, "laptop-1", Some(address)).await;
    let machine = MachineEnd::serve(listener, &runner, wrapt.clone());
    let (status, enabled) = rig
        .post(
            &format!("/api/v1/admin/runners/{}:enable", runner.profile),
            Some(json!({"acknowledge": true})),
        )
        .await;
    assert_eq!(status, 200, "{enabled}");

    // Before the move the control plane `cp-source` serves the profile on the source: a fenced
    // poll takes the lease there.
    let source_now = rig.w.t.clock.now().as_jiff().as_second();
    let path = format!(
        "/api/internal/sandbox/commands?runner={}&owner=cp-source",
        runner.profile
    );
    let proof = wrapt_runner_pairing::sign_proof(&runner.key, "GET", &path, source_now);
    let mut request = Request::builder()
        .method("GET")
        .uri(&path)
        .header(header::AUTHORIZATION, format!("Bearer {}", runner.token))
        .header("wrapt-runner-proof", proof)
        .body(Body::empty())
        .unwrap();
    request
        .extensions_mut()
        .insert(axum::extract::ConnectInfo(SocketAddr::new(
            "198.51.100.7".parse().unwrap(),
            40_000,
        )));
    let source_app = wrapt_app::http::sandbox_app(&rig.w.t.app).unwrap();
    let response = send(&source_app, request, None).await;
    let status = response.status();
    assert!(
        status == 200 || status == 204,
        "the source's fenced poll: {status} {}",
        crate::support::body_text(response).await
    );
    let (held, epoch) = lease_of(rig.w.t.test.admin(), &runner.profile)
        .await
        .expect("the source holds a lease for the profile");
    assert_eq!(held, "cp-source");

    // The move.
    rig.connect().await;
    let (status, body) = rig.post("/api/v1/admin/move:start", None).await;
    assert_eq!(status, 200, "{body}");
    rig.until(&["ready"]).await;
    *rig.faults.block.lock().unwrap() = Some(":commit".to_owned());
    let moved = rig.switch(true).await;
    assert_eq!(moved["moved"]["commit_acked"], false);
    let follow = follow();
    let stop = rig.start_moved_tasks_following(follow.clone());
    *rig.faults.block.lock().unwrap() = None;
    let notice = machine.wait_told().await;
    assert_eq!(notice.to, public);
    for _ in 0..200 {
        if acknowledged(&rig, runner.id).await.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        acknowledged(&rig, runner.id).await.as_deref(),
        Some(public.as_str())
    );

    rig.dst.restart_after_move().await;
    for role in ["harness_fx_widgets", "harness_fx_gadgets"] {
        for statement in [
            format!("GRANT USAGE ON SCHEMA jobs TO {role}"),
            format!("GRANT SELECT, INSERT ON jobs.job TO {role}"),
            format!(
                "GRANT INSERT ON jobs.workflow_run, jobs.workflow_step, jobs.workflow_signal TO {role}"
            ),
        ] {
            sqlx::query(sqlx::AssertSqlSafe(statement))
                .execute(rig.dst.t.test.admin())
                .await
                .unwrap();
        }
    }
    let app = &rig.dst.t.app;
    let target_clock = rig.dst.t.clock.clone();
    Box::pin(serve_checked(app, listen, || async {
        let hub = wrapt_app::modules::threads::start_link_hub(
            app,
            sandbox,
            wrapt_threads::runner::link::LinkOptions::default(),
        )
        .await
        .expect("the new server's link hub starts");
        let (link, state) = dial_new(&notice.to, &runner, wrapt.clone()).await;
        assert_eq!(state, AcceptedState::Confirmed);
        let now = || {
            wrapt_core::time::Clock::now(target_clock.as_ref())
                .as_jiff()
                .as_second()
        };
        let host = sandbox.to_string();
        // The lease travelled: the copy names the source's owner with the source's epoch.
        assert_eq!(
            lease_of(rig.dst.t.test.admin(), &runner.profile).await,
            Some(("cp-source".to_owned(), epoch)),
            "the lease travelled in the bundle"
        );
        // Any other owner is kept out until the grace period ends.
        let (status, body) = poll_fenced(&link, &runner, &host, "cp-other", now()).await;
        assert_eq!(status, 409, "{body}");
        assert_eq!(body["code"], "runner_owned", "{body}");
        // The owner that held the lease renews it, at the same epoch.
        let (status, body) = poll_fenced(&link, &runner, &host, "cp-source", now()).await;
        assert!(status == 200 || status == 204, "{status} {body}");
        assert_eq!(
            lease_of(rig.dst.t.test.admin(), &runner.profile).await,
            Some(("cp-source".to_owned(), epoch)),
        );
        hub.stop().await;
    }))
    .await;
    stop.cancel();
}

// ---- the moved server's upgrade route ----

use wrapt_app::relocation::serve::{MiniRuntime, RestartSignal, serve_moved};
use wrapt_runner_link::LinkError;

/// What a runner that dials the moved server sees: the notice, and whether it acknowledges it.
async fn dial_moved(
    core: &str,
    p: &Paired,
    wrapt: PeerKey,
    acknowledge: bool,
) -> Result<MovedNotice, LinkError> {
    let upgraded = upgrade_dial(core).await?;
    let tls = tls_connect(
        upgraded,
        client_config(&link_key_of(&p.key), wrapt).unwrap(),
        HANDSHAKE_TIMEOUT,
    )
    .await?;
    match runner_start_or_moved(tls, &preface(p)).await? {
        RunnerStarted::Moved(pending) => {
            let notice = pending.notice().clone();
            if acknowledge {
                pending.ack().await?;
            }
            Ok(notice)
        }
        RunnerStarted::Linked(..) => panic!("a moved server never links"),
    }
}

/// Dials until the route answers a notice (the watcher needs a moment to start the notifier).
async fn told_by_route(core: &str, p: &Paired, wrapt: &PeerKey, acknowledge: bool) -> MovedNotice {
    let mut last = None;
    for _ in 0..100 {
        match dial_moved(core, p, wrapt.clone(), acknowledge).await {
            Ok(notice) => return notice,
            Err(error) => last = Some(error),
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the moved server never answered the runner: {last:?}");
}

/// A moved server over the source's database: the process after a restart, serving on `listen`.
async fn serve_moved_process(
    rig: &Rig,
    listen: SocketAddr,
) -> (
    CancellationToken,
    tokio::task::JoinHandle<Result<(), String>>,
) {
    let mut cfg = crate::support::config(
        &rig.w.t.test,
        &[
            ("WRAPT__SERVER__LISTEN", &listen.to_string()),
            ("WRAPT__THREADS__SEAT_KEY", &seat_key()),
        ],
    );
    let state = wrapt_app::relocation::startup::prepare(&mut cfg)
        .await
        .unwrap();
    let mut runtime = MiniRuntime::open(&mut cfg).await.unwrap();
    // The moved process runs on the test's clock, like everything else in the rig.
    runtime.clock = rig.w.t.clock.clone();
    let follow = follow();
    let tasks = rig.moved_tasks_with(Some(follow));
    let token = CancellationToken::new();
    let restart = RestartSignal::new(token.clone());
    let to = state.moved_to.clone();
    let shutdown = token.clone();
    let handle =
        tokio::spawn(
            async move { serve_moved(&cfg, runtime, to, &tasks, restart, shutdown).await },
        );
    wait_for(listen).await;
    (token, handle)
}

#[tokio::test(flavor = "multi_thread")]
async fn the_moved_servers_upgrade_route_answers_a_runner_that_dials_also_after_a_restart_and_not_after_the_deletion()
 {
    let Some(bin) = crate::mv::pg_bin() else {
        return;
    };
    let settings = source_settings();
    let rig = Rig::with(&bin, &borrowed(&settings), &[]).await;
    let wrapt = wrapt_peer(&rig).await;
    // A source that was itself on a server: its runner dials Wrapt.
    let runner = pair(&rig, "cloud-1", None).await;
    sqlx::query("UPDATE threads.runner_pairing SET link_direction = 'runner_dials' WHERE id = $1")
        .bind(runner.id)
        .execute(rig.w.t.test.admin())
        .await
        .unwrap();
    rig.ready().await;
    let moved = rig.switch(true).await;
    assert_eq!(moved["moved"]["commit_acked"], true);

    // The moved server serves the route; the runner reads `moved` and crashes before it
    // persisted the new address (no acknowledgement).
    let listen = free_addr();
    let core = format!("http://{listen}");
    let (token, handle) = serve_moved_process(&rig, listen).await;
    let notice = told_by_route(&core, &runner, &wrapt, false).await;
    assert_eq!(notice.to, rig.target_origin());
    assert_eq!(
        notice.direction,
        wrapt_runner_link::MovedDirection::WraptDials
    );
    assert_eq!(acknowledged(&rig, runner.id).await, None);

    // The moved server restarts: it still answers, and now the runner acknowledges.
    token.cancel();
    handle.await.unwrap().unwrap();
    let (token, handle) = serve_moved_process(&rig, listen).await;
    let notice = told_by_route(&core, &runner, &wrapt, true).await;
    assert_eq!(notice.to, rig.target_origin());
    for _ in 0..100 {
        if acknowledged(&rig, runner.id).await.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        acknowledged(&rig, runner.id).await.as_deref(),
        Some(rig.target_origin().as_str())
    );

    // The copy is deleted after 30 days: the route stops answering, with no notice.
    rig.w
        .t
        .clock
        .advance(jiff::SignedDuration::from_hours(24 * 30));
    for _ in 0..300 {
        let deleted: bool =
            sqlx::query_scalar("SELECT fallback_deleted_at IS NOT NULL FROM relocation.instance")
                .fetch_one(rig.w.t.test.admin())
                .await
                .unwrap();
        if deleted {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let after = dial_moved(&core, &runner, wrapt.clone(), true).await;
    assert!(
        after.is_err(),
        "no answer once the copy is deleted: {after:?}"
    );
    token.cancel();
    handle.await.unwrap().unwrap();
}
