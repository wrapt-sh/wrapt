//! OV4d group E: creating a server at DigitalOcean from Admin > Runners through the composed app,
//! with the real connector against `FakeDigitalOcean` on loopback. The company's account is
//! connected through the engine, the machine is a claim of the token found in the user data the
//! fake recorded, and the server is destroyed at the fake. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::support;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::integrations::{Api, Session, borrowed, master_key};
use support::{MAYA, TOM, session_cx};
use url::Url;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::principal::Role;
use wrapt_core::time::Clock as _;
use wrapt_integrations::CallbackParams;
use wrapt_integrations_api::ScopeKind;
use wrapt_integrations_api::dto::Connection;
use wrapt_integrations_digitalocean::fake::FakeDigitalOcean;
use wrapt_runner_pairing::{MachineKey, Metadata, PairingToken, canonical_json, sign_claim};
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

const SERVERS: &str = "/api/v1/admin/runner-servers";
const SANDBOX_LISTEN: &str = "127.0.0.1:18082";

struct World {
    api: Api,
    fake: FakeDigitalOcean,
}

async fn world() -> World {
    let fake = FakeDigitalOcean::start().await;
    let sha = "a".repeat(64);
    let image = format!("registry.example/wrapt/thread@sha256:{}", "b".repeat(64));
    let settings: Vec<(String, String)> = [
        ("WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY", master_key()),
        (
            "WRAPT__INTEGRATIONS__DIGITALOCEAN__CLIENT_ID",
            fake.client_id().to_owned(),
        ),
        (
            "WRAPT__INTEGRATIONS__DIGITALOCEAN__CLIENT_SECRET",
            fake.client_secret().to_owned(),
        ),
        (
            "WRAPT__INTEGRATIONS__DIGITALOCEAN__AUTH_URL",
            fake.auth_url().to_string(),
        ),
        (
            "WRAPT__INTEGRATIONS__DIGITALOCEAN__TOKEN_URL",
            fake.token_url().to_string(),
        ),
        (
            "WRAPT__INTEGRATIONS__DIGITALOCEAN__REVOKE_URL",
            fake.revoke_url().to_string(),
        ),
        (
            "WRAPT__INTEGRATIONS__DIGITALOCEAN__API_BASE_URL",
            fake.api_base_url().to_string(),
        ),
        // The pairing settings the cloud-init block needs: a loopback core address and the
        // installer's inputs.
        (
            "WRAPT__THREADS__PAIRING__CORE_URL",
            "http://127.0.0.1:18080".to_owned(),
        ),
        (
            "WRAPT__THREADS__PAIRING__RUNNER_BINARY_URL",
            "https://downloads.wrapt.example/wrapt-sandbox".to_owned(),
        ),
        ("WRAPT__THREADS__PAIRING__RUNNER_BINARY_SHA256", sha),
        ("WRAPT__THREADS__PAIRING__THREAD_IMAGE", image),
        ("WRAPT__SERVER__SANDBOX_LISTEN", SANDBOX_LISTEN.to_owned()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    let api = Api::new(&borrowed(&settings)).await;
    World { api, fake }
}

/// Connects DigitalOcean for `cx` through the engine: start, "Authorize" at the fake, callback.
async fn connect(w: &World, cx: &Ctx, scope: ScopeKind) -> Connection {
    let integrations = &w.api.t.app.platform.integrations;
    let started = integrations
        .oauth_start(cx, "digitalocean", scope, None)
        .await
        .expect("started");
    let back = w
        .fake
        .approve_consent(&Url::parse(&started.authorize_url).unwrap());
    let query = |name: &str| {
        back.query_pairs()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.into_owned())
    };
    integrations
        .oauth_complete(
            cx,
            CallbackParams {
                state: query("state"),
                code: query("code"),
                error: None,
            },
        )
        .await
        .expect("connected")
}

fn admin(w: &World) -> Ctx {
    session_cx(&w.api.t, MAYA, Role::Admin, 0)
}

async fn call(
    w: &World,
    who: &Session,
    verb: &str,
    uri: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let (status, body, _) = w
        .api
        .call_with(Some(who), verb, uri, body.as_ref(), &[])
        .await;
    (status, body)
}

async fn drain_jobs(w: &World) {
    drain_until_idle(
        &w.api.t.app.jobs,
        w.api.t.test.db(),
        DrainOptions::new().with_clock(w.api.t.clock.clone()),
    )
    .await
    .unwrap();
}

fn token_in(user_data: &str) -> PairingToken {
    let start = user_data
        .find("wrpt_pair_")
        .expect("a token in the user data");
    let token: String = user_data[start..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    PairingToken::parse(&token).unwrap()
}

fn metadata() -> Metadata {
    Metadata {
        hostname: "cloud-1.example".to_owned(),
        kind: "docker".to_owned(),
        backend_identity: "docker:3b1f6a52-fictional".to_owned(),
        capabilities: json!({"docker_in_thread": "unprivileged", "isolation": "container"}),
        docker_host: "unix:///var/run/docker.sock".to_owned(),
        k8s: None,
        link: None,
    }
}

/// What the installed machine does: signs the claim with its own key and posts it to the
/// sandbox listener, which has no bearer token for it yet.
async fn claim(w: &World, key: &MachineKey, token: &PairingToken) -> (u16, Value) {
    let now = w.api.t.clock.now().as_jiff().as_second();
    let body = sign_claim(key, token, &canonical_json(&metadata()), now);
    let mut req = Request::builder()
        .method("POST")
        .uri("/api/internal/runner-pairing/v1/claim")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap();
    req.extensions_mut()
        .insert(axum::extract::ConnectInfo(std::net::SocketAddr::new(
            "198.51.100.7".parse().unwrap(),
            40_000,
        )));
    let sandbox = wrapt_app::http::sandbox_app(&w.api.t.app).unwrap();
    let res = support::send(&sandbox, req, None).await;
    let status = res.status().as_u16();
    (status, support::body_json(res).await)
}

#[tokio::test]
async fn an_admin_creates_a_digitalocean_server_that_pairs_and_is_destroyed_at_the_provider() {
    let w = world().await;
    let org = connect(&w, &admin(&w), ScopeKind::Org).await;
    let maya = &w.api.maya;

    // The choice is available with the company's account.
    let (status, options) = call(&w, maya, "GET", &format!("{SERVERS}/options"), None).await;
    assert_eq!(status, 200, "{options}");
    let digitalocean = options["choices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["choice"] == "digitalocean")
        .unwrap();
    assert_eq!(digitalocean["available"], true, "{options}");
    let connections = options["digitalocean"]["connections"].as_array().unwrap();
    assert_eq!(connections.len(), 1, "{options}");
    assert_eq!(connections[0]["id"], org.id.as_uuid().to_string());
    assert_eq!(connections[0]["scope"], "org");

    // Create a server: the fake records one droplet whose user data is the cloud-init block.
    let (status, created) = call(
        &w,
        maya,
        "POST",
        SERVERS,
        Some(json!({
            "provider": "digitalocean",
            "connection": org.id.as_uuid(),
            "name": "cloud-1",
            "region": "fra1",
            "size": "s-2vcpu-4gb",
        })),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    let id = created["id"].as_str().unwrap().to_owned();
    let droplets = w.fake.created();
    assert_eq!(droplets.len(), 1);
    assert_eq!(droplets[0].name, "cloud-1");
    assert!(droplets[0].user_data.starts_with("#cloud-config"));
    assert!(droplets[0].tags.contains(&format!("wrapt-server-{id}")));

    // The machine claims the token from its user data with a fresh key.
    let key = MachineKey::generate().unwrap();
    let (status, claimed) = claim(&w, &key, &token_in(&droplets[0].user_data)).await;
    assert_eq!(status, 200, "{claimed}");
    assert_eq!(claimed["state"], "pending");
    let pairing = claimed["pairing_id"].as_str().unwrap().to_owned();

    // The admin compares the fingerprint, confirms it and enables the runner.
    let (status, confirmed) = call(
        &w,
        maya,
        "POST",
        &format!("/api/v1/admin/runner-pairings/{pairing}:confirm"),
        Some(json!({"fingerprint": key.fingerprint()})),
    )
    .await;
    assert_eq!(status, 200, "{confirmed}");
    let (status, enabled) = call(
        &w,
        maya,
        "POST",
        "/api/v1/admin/runners/cloud-1:enable",
        Some(json!({"acknowledge": true})),
    )
    .await;
    assert_eq!(status, 200, "{enabled}");
    assert_eq!(enabled["enabled"], true);

    // The droplet is active at the fake; the reconcile job settles the server as running.
    w.api.t.clock.advance(jiff::SignedDuration::from_secs(61));
    drain_jobs(&w).await;
    let (status, one) = call(&w, maya, "GET", &format!("{SERVERS}/{id}"), None).await;
    assert_eq!(status, 200, "{one}");
    assert_eq!(one["state"], "running", "{one}");
    assert_eq!(one["profiles"], json!(["cloud-1"]));

    // Nothing remains on it: destroy at the provider.
    let (status, check) = call(
        &w,
        maya,
        "GET",
        &format!("{SERVERS}/{id}/destroy-check"),
        None,
    )
    .await;
    assert_eq!(status, 200, "{check}");
    assert_eq!(check["allowed"], true, "{check}");
    let (status, destroyed) = call(
        &w,
        maya,
        "POST",
        &format!("{SERVERS}/{id}:destroy"),
        Some(json!({"mode": "provider"})),
    )
    .await;
    assert_eq!(status, 200, "{destroyed}");
    assert_eq!(destroyed["state"], "destroyed");
    assert!(w.fake.droplets().is_empty(), "the droplet is deleted");

    // The profile is kept, retired and disabled.
    let (status, profile) = call(&w, maya, "GET", "/api/v1/admin/runners/cloud-1", None).await;
    assert_eq!(status, 200, "{profile}");
    assert_eq!(profile["enabled"], false, "{profile}");
    assert!(profile["retired_at"].is_string(), "{profile}");
}

#[tokio::test]
async fn another_admins_own_account_is_not_offered_and_cannot_create() {
    let w = world().await;
    let org = connect(&w, &admin(&w), ScopeKind::Org).await;
    // Tom is an admin here: his own connection belongs to him alone.
    let toms = connect(
        &w,
        &session_cx(&w.api.t, TOM, Role::Admin, 0),
        ScopeKind::User,
    )
    .await;
    let maya = &w.api.maya;

    let (status, options) = call(&w, maya, "GET", &format!("{SERVERS}/options"), None).await;
    assert_eq!(status, 200, "{options}");
    let ids: Vec<&str> = options["digitalocean"]["connections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    let org_id = org.id.as_uuid().to_string();
    let toms_id = toms.id.as_uuid().to_string();
    assert!(ids.contains(&org_id.as_str()), "{ids:?}");
    assert!(!ids.contains(&toms_id.as_str()), "{ids:?}");

    let (status, refused) = call(
        &w,
        maya,
        "POST",
        SERVERS,
        Some(json!({
            "provider": "digitalocean",
            "connection": toms.id.as_uuid(),
            "name": "cloud-2",
            "region": "fra1",
            "size": "s-2vcpu-4gb",
        })),
    )
    .await;
    assert_eq!(status, 403, "{refused}");
    assert_eq!(refused["reason"], "cloud_connection_not_yours", "{refused}");
    assert!(w.fake.created().is_empty(), "no droplet was created");
}

#[tokio::test]
async fn an_admin_starts_a_temporary_server_sees_it_idle_and_removes_it() {
    let w = world().await;
    let org = connect(&w, &admin(&w), ScopeKind::Org).await;
    let maya = &w.api.maya;

    let (status, created) = call(
        &w,
        maya,
        "POST",
        SERVERS,
        Some(json!({
            "provider": "digitalocean",
            "connection": org.id.as_uuid(),
            "name": "burst-1",
            "region": "fra1",
            "size": "s-2vcpu-4gb",
            "burst": true,
        })),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    assert_eq!(created["burst"], true, "{created}");
    assert!(created["usage"]["as_of"].is_string(), "{created}");
    let id = created["id"].as_str().unwrap().to_owned();

    // The machine claims its token; the admin confirms it and enables the runner.
    let droplets = w.fake.created();
    let key = MachineKey::generate().unwrap();
    let (status, claimed) = claim(&w, &key, &token_in(&droplets[0].user_data)).await;
    assert_eq!(status, 200, "{claimed}");
    let pairing = claimed["pairing_id"].as_str().unwrap().to_owned();
    let (status, confirmed) = call(
        &w,
        maya,
        "POST",
        &format!("/api/v1/admin/runner-pairings/{pairing}:confirm"),
        Some(json!({"fingerprint": key.fingerprint()})),
    )
    .await;
    assert_eq!(status, 200, "{confirmed}");
    let (status, enabled) = call(
        &w,
        maya,
        "POST",
        "/api/v1/admin/runners/burst-1:enable",
        Some(json!({"acknowledge": true})),
    )
    .await;
    assert_eq!(status, 200, "{enabled}");

    // Running, with nothing on it: idle, and the cost grows.
    w.api.t.clock.advance(jiff::SignedDuration::from_secs(61));
    drain_jobs(&w).await;
    w.api.t.clock.advance(jiff::SignedDuration::from_secs(600));
    let (status, one) = call(&w, maya, "GET", &format!("{SERVERS}/{id}"), None).await;
    assert_eq!(status, 200, "{one}");
    assert_eq!(one["state"], "running", "{one}");
    assert_eq!(one["burst"], true, "{one}");
    let usage = &one["usage"];
    assert_eq!(usage["busy_threads"], 0, "{one}");
    assert!(usage["idle_since"].is_string(), "{one}");
    assert_eq!(usage["cost_state"], "growing", "{one}");
    assert!(usage["cost_so_far"].as_f64().unwrap() > 0.0, "{one}");
    let (_, profile) = call(&w, maya, "GET", "/api/v1/admin/runners/burst-1", None).await;
    assert_eq!(profile["server"]["burst"], true, "{profile}");

    // Remove it: destroyed at the provider, the figure is final, the profile kept and retired.
    let (status, destroyed) = call(
        &w,
        maya,
        "POST",
        &format!("{SERVERS}/{id}:destroy"),
        Some(json!({"mode": "provider"})),
    )
    .await;
    assert_eq!(status, 200, "{destroyed}");
    assert_eq!(destroyed["state"], "destroyed");
    assert_eq!(destroyed["usage"]["cost_state"], "final", "{destroyed}");
    assert!(w.fake.droplets().is_empty(), "the droplet is deleted");
    let (_, profile) = call(&w, maya, "GET", "/api/v1/admin/runners/burst-1", None).await;
    assert!(profile["retired_at"].is_string(), "{profile}");
}

/// OV4d2: a server created from a computer without a stable address. No `core_url`, `seat_key`
/// set: Wrapt dials the server it creates. The fake answers `127.0.0.1` as the droplet's address,
/// a token-mode machine end listens there on an ephemeral port (the join port), and after its
/// join a link machine end takes the same address.
mod laptop {
    use super::*;

    use std::net::SocketAddr;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, SystemTime};

    use base64::Engine as _;
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;
    use tokio_util::sync::CancellationToken;
    use wrapt_runner_link::{PeerKey, StreamKind};
    use wrapt_runner_pairing::server::machine_router_with_interval;
    use wrapt_runner_pairing::{Joined, MachineSession, PublicKey, sign_status};

    use crate::threads_internal::link::{MachineEnd, fast, http_over, link_key_of, until};

    const CONTROL_PLANE: &str = "control-plane";

    async fn settings(fake: &FakeDigitalOcean) -> Vec<(String, String)> {
        let seat =
            base64::engine::general_purpose::STANDARD.encode(b"fictional-link-seat-key-32-bytes");
        let image = format!("registry.example/wrapt/thread@sha256:{}", "b".repeat(64));
        [
            ("WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY", master_key()),
            (
                "WRAPT__INTEGRATIONS__DIGITALOCEAN__CLIENT_ID",
                fake.client_id().to_owned(),
            ),
            (
                "WRAPT__INTEGRATIONS__DIGITALOCEAN__CLIENT_SECRET",
                fake.client_secret().to_owned(),
            ),
            (
                "WRAPT__INTEGRATIONS__DIGITALOCEAN__AUTH_URL",
                fake.auth_url().to_string(),
            ),
            (
                "WRAPT__INTEGRATIONS__DIGITALOCEAN__TOKEN_URL",
                fake.token_url().to_string(),
            ),
            (
                "WRAPT__INTEGRATIONS__DIGITALOCEAN__REVOKE_URL",
                fake.revoke_url().to_string(),
            ),
            (
                "WRAPT__INTEGRATIONS__DIGITALOCEAN__API_BASE_URL",
                fake.api_base_url().to_string(),
            ),
            // No `core_url`: the instance has no address a server could reach.
            (
                "WRAPT__THREADS__PAIRING__RUNNER_BINARY_URL",
                "https://downloads.wrapt.example/wrapt-sandbox".to_owned(),
            ),
            (
                "WRAPT__THREADS__PAIRING__RUNNER_BINARY_SHA256",
                "a".repeat(64),
            ),
            ("WRAPT__THREADS__PAIRING__THREAD_IMAGE", image),
            ("WRAPT__THREADS__SEAT_KEY", seat),
            (
                "WRAPT__THREADS__CONTROL_PLANE_ACCOUNTS",
                CONTROL_PLANE.to_owned(),
            ),
            ("WRAPT__SERVER__SANDBOX_LISTEN", SANDBOX_LISTEN.to_owned()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect()
    }

    /// The app, its sandbox listener on a loopback port and the link hub with fast timings.
    struct Live {
        w: World,
        sandbox: SocketAddr,
        hub: Option<wrapt_threads::runner::link::LinkHubHandle>,
        server: CancellationToken,
        server_task: JoinHandle<Result<(), String>>,
    }

    impl Live {
        async fn stop(mut self) {
            if let Some(hub) = self.hub.take() {
                hub.stop().await;
            }
            self.server.cancel();
            let _ = self.server_task.await;
        }
    }

    /// `join_port` is the port the machine end listens on: the composition's join port.
    async fn live(join_port: u16) -> Live {
        let fake = FakeDigitalOcean::start().await;
        fake.set_public_ipv4("127.0.0.1");
        let settings = settings(&fake).await;
        let api = Api::new_with_join_port(&borrowed(&settings), join_port).await;
        let w = World { api, fake };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let sandbox = listener.local_addr().unwrap();
        let app = wrapt_app::http::sandbox_app_for(&w.api.t.app, sandbox).unwrap();
        let server = CancellationToken::new();
        let server_task = tokio::spawn(wrapt_app::http::serve(listener, app, server.clone()));
        let hub = wrapt_app::modules::threads::start_link_hub(&w.api.t.app, sandbox, fast()).await;
        assert!(hub.is_some(), "the seat key starts the link hub");
        Live {
            w,
            sandbox,
            hub,
            server,
            server_task,
        }
    }

    /// The pairing listener of a server waiting for Wrapt, in token mode.
    struct Waiting {
        task: JoinHandle<()>,
        joined: Arc<Mutex<Vec<Joined>>>,
    }

    fn start_waiting(
        listener: TcpListener,
        token: &PairingToken,
        wrapt_key: PublicKey,
        key: Arc<MachineKey>,
        w: &World,
    ) -> Waiting {
        let clock = w.api.t.clock.clone();
        let now = move || {
            SystemTime::UNIX_EPOCH
                + Duration::from_secs(u64::try_from(clock.now().as_jiff().as_second()).unwrap())
        };
        let session = Arc::new(Mutex::new(MachineSession::with_token(
            token,
            wrapt_key,
            now(),
        )));
        let joined: Arc<Mutex<Vec<Joined>>> = Arc::default();
        let seen = joined.clone();
        let mut meta = metadata();
        meta.link = Some(vec![1]);
        let router = machine_router_with_interval(
            session,
            key,
            move || meta.clone(),
            move |j| seen.lock().unwrap().push(j),
            now,
            Duration::ZERO,
        );
        let task = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });
        Waiting { task, joined }
    }

    async fn server_json(w: &World, id: &str) -> Value {
        let (status, one) = call(w, &w.api.maya, "GET", &format!("{SERVERS}/{id}"), None).await;
        assert_eq!(status, 200, "{one}");
        one
    }

    /// A paired poll as the machine sends it, with the proof over the full path.
    fn poll(live: &Live, runner: &str, token: &str, key: &MachineKey) -> String {
        let path = format!("/api/internal/sandbox/commands?runner={runner}");
        let now = live.w.api.t.clock.now().as_jiff().as_second();
        let signed = wrapt_runner_pairing::sign_proof(key, "GET", &path, now);
        format!(
            "GET {path} HTTP/1.1\r\nhost: {}\r\nauthorization: Bearer {token}\r\nconnection: close\r\n\
             wrapt-runner-proof: {signed}\r\n\r\n",
            live.sandbox
        )
    }

    fn status_request(key: &MachineKey, pairing: &str, now: i64) -> String {
        let body = serde_json::to_string(&sign_status(key, pairing, now)).unwrap();
        format!(
            "POST /api/internal/runner-pairing/v1/status HTTP/1.1\r\nhost: wrapt.example\r\n\
             content-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    fn body_of(text: &str) -> Value {
        // The body may arrive chunked: take the JSON object between the outer braces.
        let body = text.split_once("\r\n\r\n").map_or("", |(_, b)| b);
        let (start, end) = (body.find('{').unwrap(), body.rfind('}').unwrap());
        serde_json::from_str(&body[start..=end]).unwrap()
    }

    #[tokio::test]
    async fn a_laptop_creates_a_digitalocean_server_that_wrapt_joins_confirms_and_destroys() {
        // The join port: the machine end's listener is bound before the app learns the port, so
        // nothing is refused while Wrapt dials the published address.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let live = live(port).await;
        let w = &live.w;
        let org = connect(w, &admin(w), ScopeKind::Org).await;
        let maya = &w.api.maya;

        // 1. DigitalOcean is offered and has no stable address.
        let (status, options) = call(w, maya, "GET", &format!("{SERVERS}/options"), None).await;
        assert_eq!(status, 200, "{options}");
        let digitalocean = options["choices"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["choice"] == "digitalocean")
            .unwrap();
        assert_eq!(digitalocean["available"], true, "{options}");
        assert_eq!(options["stable_address"], false, "{options}");

        // 2. Create the server; read the token and Wrapt's key from the recorded user data.
        let (status, created) = call(
            w,
            maya,
            "POST",
            SERVERS,
            Some(json!({
                "provider": "digitalocean",
                "connection": org.id.as_uuid(),
                "name": "cloud-1",
                "region": "fra1",
                "size": "s-2vcpu-4gb",
            })),
        )
        .await;
        assert_eq!(status, 201, "{created}");
        let id = created["id"].as_str().unwrap().to_owned();
        let droplets = w.fake.created();
        assert_eq!(droplets.len(), 1);
        let user_data = &droplets[0].user_data;
        assert!(user_data.contains("--wait-for-wrapt"), "{user_data}");
        assert!(!user_data.contains("--server"), "{user_data}");
        let line: String =
            sqlx::query_scalar("SELECT public_key FROM threads.runner_link_key WHERE id = 1")
                .fetch_one(w.api.t.test.admin())
                .await
                .unwrap();
        assert!(user_data.contains(&line), "Wrapt's key is in the user data");
        let token = token_in(user_data);
        let key = Arc::new(MachineKey::generate().unwrap());
        let machine = start_waiting(
            listener,
            &token,
            PublicKey::parse(&line).unwrap(),
            key.clone(),
            w,
        );

        // 3. Jobs settle the server; the join happens.
        let peer = PeerKey::from_openssh(&line).unwrap();
        until("the server joined", || async {
            w.api.t.clock.advance(jiff::SignedDuration::from_secs(61));
            drain_jobs(w).await;
            let one = server_json(w, &id).await;
            (one["state"] == "running" && one["join"]["state"] == "joined").then_some(())
        })
        .await;
        // While the pairing listener still holds the address the hub's link dial fails and it
        // joins again with the recorded pairing id, so there may be more than one join.
        assert!(!machine.joined.lock().unwrap().is_empty());
        let firewalls = w.fake.firewalls();
        assert_eq!(firewalls.len(), 1, "{firewalls:?}");
        assert_eq!(firewalls[0].name, format!("wrapt-server-{id}"));
        let all = json!(["0.0.0.0/0", "::/0"]);
        let bodies = w.fake.firewall_bodies();
        assert_eq!(bodies.len(), 1, "{bodies:?}");
        assert_eq!(
            bodies[0]["inbound_rules"],
            json!([{"protocol": "tcp", "ports": port.to_string(), "sources": {"addresses": all}}])
        );
        let (pairing, state, direction, address): (Uuid, String, Option<String>, Option<String>) =
            sqlx::query_as(
                "SELECT id, state, link_direction, link_address
                 FROM threads.runner_pairing WHERE profile = 'cloud-1'",
            )
            .fetch_one(w.api.t.test.admin())
            .await
            .unwrap();
        assert_eq!(state, "pending");
        assert_eq!(direction.as_deref(), Some("wrapt_dials"));
        assert_eq!(address, Some(format!("127.0.0.1:{port}")));

        // The link end takes the address once the join is done.
        machine.task.abort();
        let end = MachineEnd::start(
            &format!("127.0.0.1:{port}"),
            &link_key_of(&key),
            peer,
            pairing,
            &[1],
        )
        .await;
        let link = end.next_link().await;

        // 4. Before confirmation: /control only, no account token.
        assert!(matches!(
            link.open(StreamKind::ThreadCore).await,
            Err(wrapt_runner_link::OpenError::Forbidden)
        ));
        assert!(matches!(
            link.open(StreamKind::Console).await,
            Err(wrapt_runner_link::OpenError::Forbidden)
        ));
        let now = || w.api.t.clock.now().as_jiff().as_second();
        let (status, text) = http_over(
            &link,
            StreamKind::Control,
            &status_request(&key, &pairing.to_string(), now()),
        )
        .await;
        assert_eq!(status, 200, "{text}");
        let answer = body_of(&text);
        assert_eq!(answer["state"], "pending", "{text}");
        assert!(answer.get("token").is_none_or(Value::is_null), "{text}");

        // The admin confirms the fingerprint (a fresh session passes step-up).
        let (status, confirmed) = call(
            w,
            maya,
            "POST",
            &format!("/api/v1/admin/runner-pairings/{pairing}:confirm"),
            Some(json!({"fingerprint": key.fingerprint()})),
        )
        .await;
        assert_eq!(status, 200, "{confirmed}");

        // The machine now receives its account token and a paired poll passes the real guard.
        let token = until("the account token", || async {
            let (status, text) = http_over(
                &link,
                StreamKind::Control,
                &status_request(&key, &pairing.to_string(), now()),
            )
            .await;
            assert_eq!(status, 200, "{text}");
            body_of(&text)["token"].as_str().map(str::to_owned)
        })
        .await;
        let (status, text) = http_over(
            &link,
            StreamKind::Control,
            &poll(&live, "cloud-1", &token, &key),
        )
        .await;
        assert!(status == 200 || status == 204, "{status} {text}");
        let _ = CONTROL_PLANE;

        // 5. Destroy at the provider: the droplet, then its firewall.
        let (status, destroyed) = call(
            w,
            maya,
            "POST",
            &format!("{SERVERS}/{id}:destroy"),
            Some(json!({"mode": "provider"})),
        )
        .await;
        assert_eq!(status, 200, "{destroyed}");
        assert_eq!(destroyed["state"], "destroyed");
        assert!(w.fake.droplets().is_empty(), "the droplet is deleted");
        assert!(w.fake.firewalls().is_empty(), "the firewall is deleted");
        let deletes: Vec<String> = w
            .fake
            .requests()
            .into_iter()
            .filter(|r| r.method == "DELETE")
            .map(|r| r.path)
            .collect();
        let at = |needle: &str| deletes.iter().position(|p| p.contains(needle));
        assert!(
            at("/droplets/").unwrap() < at("/firewalls/").unwrap(),
            "{deletes:?}"
        );
        end.stop().await;
        live.stop().await;
    }
}
