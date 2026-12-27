//! OV4g2 T3: the runner agent's side of `wrapt-agent.v1`: the agent stream, the home routes, the
//! journal crash points of the spool, the move forward and the loopback dial (D7).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::disallowed_methods)]
use crate::fake_core;
use crate::fixtures;
use crate::home_rig::{NOW, PAIRING, Rig};

use std::{
    net::SocketAddr,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU16, AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime},
};

use tokio::{
    net::{TcpListener, TcpStream},
    sync::{mpsc, watch},
    task::JoinHandle,
};
use wrapt_runner_link::{
    Backoff, HANDSHAKE_TIMEOUT, LinkIo, LinkKey, PairingCheck, PeerKey, Preface, StreamKind,
    StreamPolicy, WraptLink,
    agent::{
        AgentClient, AgentResponse, HomeCapability, HomeGrant, InstallState, SignedGrant,
        SpoolRequest, serve_agent, sign_grant,
    },
    client_config, dial_tls,
    moved::{MovedDirection, MovedNotice, MovedOutcome, wrapt_answer_moved},
    peer_key_of, server_config_any_ed25519, tls_accept, wrapt_start,
};
use wrapt_runner_pairing::{LinkDirection, LinkInfo, server::Clock};
use wrapt_sandbox::{
    cli::{CliError, Command},
    runner_agent::{
        self, AgentEnd, AgentEvent, AgentSettings, AgentTuning, RunnerKind,
        home::{HomeAgent, HomeTuning},
        state::{MovedRecord, PairingFile, RunnerFile},
    },
    testing::fake_docker::FakeDocker,
};

async fn until<T>(what: &str, mut probe: impl FnMut() -> Option<T>) -> T {
    // A deadlock guard, not a performance assertion.
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Some(found) = probe() {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for: {what}"))
}

fn fixed_clock() -> Clock {
    Arc::new(|| SystemTime::UNIX_EPOCH + Duration::from_secs(u64::try_from(NOW).unwrap()))
}

// ---- the routes, over a real HTTP/2 agent channel (no link) ----

struct Side {
    agent: Arc<HomeAgent>,
    client: AgentClient,
}

fn tuning(rig: &Rig, target: SocketAddr) -> HomeTuning {
    HomeTuning {
        env: Some(rig.env.clone()),
        move_target: target,
        loopback_port: 443,
        tick: Duration::from_millis(10),
    }
}

fn test_paths(rig: &Rig) -> runner_agent::state::Paths {
    runner_agent::state::Paths::new(&rig.env.state, &rig.env.state.join("run"))
}

fn nowhere() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 9))
}

async fn side_for(rig: &Rig, kind: RunnerKind, target: SocketAddr) -> Side {
    let agent = HomeAgent::new(
        &rig.env.state,
        kind,
        &tuning(rig, target),
        fixed_clock(),
        &test_paths(rig),
    );
    let (a, b) = tokio::io::duplex(1 << 20);
    tokio::spawn(serve_agent(a, agent.clone()));
    let client = AgentClient::connect(b).await.unwrap();
    Side { agent, client }
}

async fn side(rig: &Rig) -> Side {
    side_for(rig, RunnerKind::Docker, nowhere()).await
}

fn rig() -> Rig {
    let rig = Rig::new();
    // The fake programs and the helper's directories.
    rig.install_cli();
    rig
}

impl Side {
    async fn get(&self, path: &str) -> AgentResponse {
        self.client
            .request("GET", path, &[], Vec::new().into())
            .await
            .unwrap()
    }
    async fn post_raw(&self, path: &str, body: Vec<u8>) -> AgentResponse {
        self.client
            .request(
                "POST",
                path,
                &[("content-type".into(), "application/json".into())],
                body.into(),
            )
            .await
            .unwrap()
    }
    async fn post(&self, path: &str, signed: &SignedGrant) -> AgentResponse {
        self.post_raw(path, serde_json::to_vec(signed).unwrap())
            .await
    }
    async fn install(&self, signed: &SignedGrant) -> AgentResponse {
        self.post("/agent/v1/home/installs", signed).await
    }
    async fn remove(&self, signed: &SignedGrant) -> AgentResponse {
        self.post("/agent/v1/home/removals", signed).await
    }
}

fn json(answer: &AgentResponse) -> serde_json::Value {
    serde_json::from_slice(&answer.body).unwrap_or_else(|_| {
        panic!(
            "not JSON ({}): {}",
            answer.status,
            String::from_utf8_lossy(&answer.body)
        )
    })
}

fn spool_files(rig: &Rig) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(rig.spool())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn entry_path(rig: &Rig, grant: &str) -> PathBuf {
    rig.env
        .state
        .join("home/installs")
        .join(format!("{grant}.json"))
}

fn entry(rig: &Rig, grant: &str) -> Option<serde_json::Value> {
    serde_json::from_slice(&std::fs::read(entry_path(rig, grant)).ok()?).ok()
}

fn entries(rig: &Rig) -> usize {
    std::fs::read_dir(rig.env.state.join("home/installs"))
        .map(Iterator::count)
        .unwrap_or(0)
}

fn set_state(rig: &Rig, grant: &HomeGrant, state: InstallState) {
    rig.seed(grant, |r| {
        r.state = state;
        r.stack_started = true;
    });
}

#[tokio::test]
async fn the_home_route_answers_the_capability_or_its_reason() {
    let rig = rig();
    let side = side(&rig).await;
    let answer = side.get("/agent/v1/home").await;
    assert_eq!(answer.status, 200);
    let capability: HomeCapability = serde_json::from_slice(&answer.body).unwrap();
    assert_eq!(
        capability,
        HomeCapability::Available {
            fingerprint: rig.fingerprint.clone(),
            os: "ubuntu-24.04".into(),
            kind: "docker".into()
        }
    );
    // The runner kind decides first.
    let lima = side_for(&rig, RunnerKind::Lima, nowhere()).await;
    assert_eq!(json(&lima.get("/agent/v1/home").await)["reason"], "kind");
    // Then the machine: a busy port.
    rig.set_listening(443);
    let busy = json(&side.get("/agent/v1/home").await);
    assert_eq!(busy["available"], false);
    assert_eq!(busy["reason"], "ports_busy");
    // A machine installed without `--home`.
    std::fs::remove_file(&rig.env.home_conf).unwrap();
    assert_eq!(
        json(&side.get("/agent/v1/home").await)["reason"],
        "not_offered"
    );
}

#[tokio::test]
async fn an_install_grant_is_journaled_then_spooled_and_answered_queued() {
    let rig = rig();
    let side = side(&rig).await;
    let grant = rig.grant_install();
    let signed = rig.sign(&grant);
    let answer = side.install(&signed).await;
    assert_eq!(
        answer.status,
        200,
        "{}",
        String::from_utf8_lossy(&answer.body)
    );
    let status = json(&answer);
    assert_eq!(status["grant"], grant.grant);
    assert_eq!(status["state"], "queued");
    // The agent's entry holds the accepted grant (private) and the spool request is the grant as
    // received, named by the grant.
    let entry = entry(&rig, &grant.grant).expect("the agent's entry");
    assert_eq!(entry["state"], "accepted");
    assert_eq!(entry["signed"]["grant"], signed.grant);
    let mode = std::fs::metadata(entry_path(&rig, &grant.grant))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);
    assert_eq!(spool_files(&rig), vec![format!("{}.json", grant.grant)]);
    let spooled = std::fs::read(rig.spool().join(format!("{}.json", grant.grant))).unwrap();
    assert_eq!(SpoolRequest::from_bytes(&spooled).unwrap().signed, signed);
    // The status route answers from the agent's entry until the helper has its own.
    let again = json(
        &side
            .get(&format!("/agent/v1/home/installs/{}", grant.grant))
            .await,
    );
    assert_eq!(again["state"], "queued");
    // Then from the helper's journal.
    set_state(&rig, &grant, InstallState::Pulling);
    let helper = json(
        &side
            .get(&format!("/agent/v1/home/installs/{}", grant.grant))
            .await,
    );
    assert_eq!(helper["state"], "pulling");
    // An unknown or malformed id is a 404.
    let unknown = side
        .get("/agent/v1/home/installs/0194a6c0-0000-7000-8000-0000000fffff")
        .await;
    assert_eq!(unknown.status, 404);
    assert_eq!(
        side.get("/agent/v1/home/installs/not-an-id/x").await.status,
        404
    );
}

#[tokio::test]
async fn the_same_grant_twice_writes_one_spool_request_and_answers_the_install_status() {
    let rig = rig();
    let side = side(&rig).await;
    let grant = rig.grant_install();
    let signed = rig.sign(&grant);
    assert_eq!(side.install(&signed).await.status, 200);
    let again = side.install(&signed).await;
    assert_eq!(again.status, 200);
    assert_eq!(json(&again)["state"], "queued");
    assert_eq!(entries(&rig), 1);
    assert_eq!(spool_files(&rig).len(), 1);
    // After the helper took it in, the same grant answers the helper's status.
    set_state(&rig, &grant, InstallState::Starting);
    assert_eq!(json(&side.install(&signed).await)["state"], "starting");
}

#[tokio::test]
async fn an_accepted_grant_posted_again_after_it_expired_answers_its_status_not_grant_expired() {
    let rig = rig();
    let first = side(&rig).await;
    let grant = rig.grant_install();
    let signed = rig.sign(&grant);
    assert_eq!(first.install(&signed).await.status, 200);
    // Long after the grant's window: the answer to the first post was lost and Wrapt asks again.
    let late: Clock = Arc::new(|| {
        SystemTime::UNIX_EPOCH + Duration::from_secs(u64::try_from(NOW + 5000).unwrap())
    });
    let agent = HomeAgent::new(
        &rig.env.state,
        RunnerKind::Docker,
        &tuning(&rig, nowhere()),
        late,
        &test_paths(&rig),
    );
    let (a, b) = tokio::io::duplex(1 << 20);
    tokio::spawn(serve_agent(a, agent.clone()));
    let later = Side {
        agent,
        client: AgentClient::connect(b).await.unwrap(),
    };
    let again = later.install(&signed).await;
    assert_eq!(
        again.status,
        200,
        "{}",
        String::from_utf8_lossy(&again.body)
    );
    assert_eq!(json(&again)["grant"], grant.grant);
    assert_eq!(entries(&rig), 1);
    // A grant the agent never accepted is still refused as expired.
    let unknown = rig.grant_install();
    let refused = later.install(&rig.sign(&unknown)).await;
    assert_eq!(json(&refused)["reason"], "grant_expired");
}

#[tokio::test]
async fn a_spent_grant_stays_refused_after_an_agent_restart() {
    let rig = rig();
    let first = side(&rig).await;
    let install = rig.grant_install();
    let remove = rig.grant_remove(&install.grant);
    let (install_signed, remove_signed) = (rig.sign(&install), rig.sign(&remove));
    assert_eq!(first.install(&install_signed).await.status, 200);
    assert_eq!(first.remove(&remove_signed).await.status, 200);
    // A new agent over the same state (a restart): the spent remove grant posted as an install
    // is refused, and the install grant again answers its status instead of starting another.
    let restarted = side(&rig).await;
    let refused = restarted.install(&remove_signed).await;
    assert_eq!(refused.status, 409);
    assert_eq!(json(&refused)["reason"], "grant_used");
    let spool_before = spool_files(&rig);
    let again = restarted.install(&install_signed).await;
    assert_eq!(again.status, 200);
    assert_eq!(json(&again)["grant"], install.grant);
    assert_eq!(spool_files(&rig), spool_before);
    assert_eq!(entries(&rig), 2);
}

#[tokio::test]
async fn crash_point_the_entry_is_written_before_the_spool_and_a_driver_tick_writes_it() {
    let rig = rig();
    let side = side(&rig).await;
    // The spool cannot be written: the entry is still there (written first) and the install is
    // accepted, because the driver keeps trying.
    std::fs::set_permissions(rig.spool(), std::fs::Permissions::from_mode(0o500)).unwrap();
    let grant = rig.grant_install();
    let answer = side.install(&rig.sign(&grant)).await;
    assert_eq!(answer.status, 200);
    assert_eq!(json(&answer)["state"], "queued");
    assert!(entry(&rig, &grant.grant).is_some());
    assert!(spool_files(&rig).is_empty());
    // A tick while it still cannot be written changes nothing and does not panic.
    side.agent.tick();
    assert!(spool_files(&rig).is_empty());
    std::fs::set_permissions(rig.spool(), std::fs::Permissions::from_mode(0o700)).unwrap();
    // A restarted agent writes the spool request on its first pass.
    let restarted = side_for(&rig, RunnerKind::Docker, nowhere()).await;
    restarted.agent.tick();
    assert_eq!(spool_files(&rig), vec![format!("{}.json", grant.grant)]);
    let spooled = std::fs::read(rig.spool().join(format!("{}.json", grant.grant))).unwrap();
    assert_eq!(
        SpoolRequest::from_bytes(&spooled).unwrap().signed,
        rig.sign(&grant)
    );
}

#[tokio::test]
async fn crash_point_a_spool_file_without_a_helper_entry_is_rewritten_never_duplicated() {
    let rig = rig();
    let side = side(&rig).await;
    let grant = rig.grant_install();
    assert_eq!(side.install(&rig.sign(&grant)).await.status, 200);
    // The spool file was lost (or never reached the helper): the tick writes it again.
    let file = rig.spool().join(format!("{}.json", grant.grant));
    std::fs::remove_file(&file).unwrap();
    side.agent.tick();
    assert!(file.exists());
    side.agent.tick();
    assert_eq!(spool_files(&rig).len(), 1);
    assert_eq!(entry(&rig, &grant.grant).unwrap()["state"], "accepted");
    assert_eq!(entries(&rig), 1);
    // The helper took it in: the entry is handed and the spool is not written again.
    set_state(&rig, &grant, InstallState::Queued);
    std::fs::remove_file(&file).unwrap();
    side.agent.tick();
    assert_eq!(entry(&rig, &grant.grant).unwrap()["state"], "handed");
    assert!(spool_files(&rig).is_empty());
}

#[tokio::test]
async fn a_grant_that_ran_out_before_the_helper_took_it_in_is_not_spooled_again() {
    let rig = rig();
    let first = side(&rig).await;
    let grant = rig.grant_install();
    assert_eq!(first.install(&rig.sign(&grant)).await.status, 200);
    std::fs::remove_file(rig.spool().join(format!("{}.json", grant.grant))).unwrap();
    // Long after the grant's window.
    let late: Clock = Arc::new(|| {
        SystemTime::UNIX_EPOCH + Duration::from_secs(u64::try_from(NOW + 5000).unwrap())
    });
    let agent = HomeAgent::new(
        &rig.env.state,
        RunnerKind::Docker,
        &tuning(&rig, nowhere()),
        late,
        &test_paths(&rig),
    );
    agent.tick();
    assert!(spool_files(&rig).is_empty());
    assert_eq!(entry(&rig, &grant.grant).unwrap()["state"], "expired");
}

#[tokio::test]
async fn every_grant_refusal_is_answered_in_order_and_writes_nothing() {
    let rig = rig();
    let side = side(&rig).await;
    let strange = LinkKey::generate();
    let ok = rig.grant_install();
    let mut cases: Vec<(&str, SignedGrant, &str)> = Vec::new();
    let mut tampered = rig.sign(&ok);
    tampered.grant = tampered.grant.replace("srv-1", "srv-2");
    cases.push(("a changed byte", tampered, "grant_signature"));
    cases.push(("another key", sign_grant(&strange, &ok), "grant_signature"));
    let mut wrong_pairing = rig.grant_install();
    wrong_pairing.pairing = "other-pairing".into();
    cases.push(("pairing", rig.sign(&wrong_pairing), "grant_pairing"));
    let mut wrong_fingerprint = rig.grant_install();
    wrong_fingerprint.fingerprint = "SHA256:another".into();
    cases.push((
        "fingerprint",
        rig.sign(&wrong_fingerprint),
        "grant_fingerprint",
    ));
    let mut expired = rig.grant_install();
    expired.issued_at = NOW - 2000;
    expired.expires_at = NOW - 1400;
    cases.push(("expired", rig.sign(&expired), "grant_expired"));
    let mut invalid = rig.grant_install();
    invalid.domain = Some("a;b.example".into());
    cases.push(("invalid", rig.sign(&invalid), "grant_invalid"));
    let mut foreign = rig.grant_install();
    foreign.server_image = Some(format!("ghcr.io/evil/wrapt@sha256:{}", "a".repeat(64)));
    cases.push(("image", rig.sign(&foreign), "image_not_allowed"));
    // The order: pairing is checked before fingerprint before the time window.
    let mut everything = rig.grant_install();
    everything.pairing = "other-pairing".into();
    everything.fingerprint = "SHA256:another".into();
    everything.issued_at = NOW - 2000;
    everything.expires_at = NOW - 1400;
    cases.push(("order", rig.sign(&everything), "grant_pairing"));
    for (name, signed, code) in cases {
        let answer = side.install(&signed).await;
        assert!(
            (400..500).contains(&answer.status),
            "{name}: {}",
            answer.status
        );
        assert_eq!(json(&answer)["reason"], code, "{name}");
        assert_eq!(entries(&rig), 0, "{name}");
        assert!(spool_files(&rig).is_empty(), "{name}");
    }
    // `used`: an accepted remove grant posted again, to the wrong route.
    let install = rig.grant_install();
    assert_eq!(side.install(&rig.sign(&install)).await.status, 200);
    let remove = rig.grant_remove(&install.grant);
    assert_eq!(side.remove(&rig.sign(&remove)).await.status, 200);
    let used = side.remove(&rig.sign(&install)).await;
    assert_eq!(json(&used)["reason"], "grant_used");
    assert!((400..500).contains(&used.status));
    // A remove grant on the install route (or the other way round) that was not spent is invalid.
    let fresh_remove = rig.grant_remove(&install.grant);
    let wrong_route = side.install(&rig.sign(&fresh_remove)).await;
    assert_eq!(json(&wrong_route)["reason"], "grant_invalid");
    assert!(entry(&rig, &fresh_remove.grant).is_none());
    let fresh_install = rig.grant_install();
    let wrong_route = side.remove(&rig.sign(&fresh_install)).await;
    assert_eq!(json(&wrong_route)["reason"], "grant_invalid");
    assert!(entry(&rig, &fresh_install.grant).is_none());
}

#[tokio::test]
async fn a_body_that_is_not_a_signed_grant_or_is_too_large_is_refused() {
    let rig = rig();
    let side = side(&rig).await;
    for body in [
        b"{".to_vec(),
        b"{}".to_vec(),
        br#"{"grant":"x","signature":"y","extra":1}"#.to_vec(),
    ] {
        let answer = side.post_raw("/agent/v1/home/installs", body).await;
        assert_eq!(answer.status, 400);
        assert_eq!(json(&answer)["reason"], "grant_invalid");
    }
    // Over the stream's body cap: refused before the handler.
    let answer = side
        .post_raw("/agent/v1/home/installs", vec![b'a'; 70 * 1024])
        .await;
    assert_eq!(answer.status, 413);
    // A grant that fits the stream but not the spool file (16 KiB) is refused too.
    let mut big = rig.grant_install();
    big.tag = Some("t".repeat(64));
    let mut signed = rig.sign(&big);
    signed.grant.push_str(&" ".repeat(17 * 1024));
    let answer = side.install(&signed).await;
    assert!((400..500).contains(&answer.status));
    assert_eq!(entries(&rig), 0);
    assert!(spool_files(&rig).is_empty());
    // Other methods and routes.
    assert_eq!(side.get("/agent/v1/home/installs").await.status, 404);
    assert_eq!(side.get("/agent/v1/nothing").await.status, 404);
    assert_eq!(
        side.post_raw("/agent/v1/home", b"{}".to_vec()).await.status,
        404
    );
}

// ---- removals and the move forward ----

struct SeenRequest {
    method: String,
    uri: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

/// A loopback stand-in for the new local Wrapt: records every request and answers `answer`.
async fn stand_in(answer: Arc<AtomicU16>) -> (SocketAddr, Arc<Mutex<Vec<SeenRequest>>>) {
    use http_body_util::{BodyExt, Full};
    use hyper::{Request, Response, body::Bytes, service::service_fn};
    use hyper_util::rt::TokioIo;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen: Arc<Mutex<Vec<SeenRequest>>> = Arc::default();
    let log = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                return;
            };
            let (log, answer) = (log.clone(), answer.clone());
            tokio::spawn(async move {
                let svc = service_fn(move |req: Request<hyper::body::Incoming>| {
                    let (log, answer) = (log.clone(), answer.clone());
                    async move {
                        let (parts, body) = req.into_parts();
                        let body = body.collect().await.unwrap().to_bytes().to_vec();
                        log.lock().unwrap().push(SeenRequest {
                            method: parts.method.to_string(),
                            uri: parts.uri.to_string(),
                            headers: parts
                                .headers
                                .iter()
                                .map(|(n, v)| {
                                    (n.to_string(), v.to_str().unwrap_or_default().to_owned())
                                })
                                .collect(),
                            body,
                        });
                        Ok::<_, std::convert::Infallible>(
                            Response::builder()
                                .status(answer.load(Ordering::SeqCst))
                                .header("content-type", "application/json")
                                .header("x-wrapt-move-answer-mac", "answer-mac")
                                .header("set-cookie", "secret=1")
                                .header("x-internal", "1")
                                .body(Full::new(Bytes::from_static(b"{\"ok\":true}")))
                                .unwrap(),
                        )
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(tcp), svc)
                    .await;
            });
        }
    });
    (addr, seen)
}

#[tokio::test]
async fn a_removal_needs_a_signed_grant_naming_a_known_install_and_is_spooled() {
    let rig = rig();
    let side = side(&rig).await;
    let install = rig.grant_install();
    assert_eq!(side.install(&rig.sign(&install)).await.status, 200);
    // An install the agent never accepted: refused.
    let unknown = rig.grant_remove("0194a6c0-0000-7000-8000-0000000eeeee");
    let refused = side.remove(&rig.sign(&unknown)).await;
    assert_eq!(refused.status, 409);
    assert_eq!(json(&refused)["reason"], "remove_refused");
    assert!(entry(&rig, &unknown.grant).is_none());
    // The known one: entry, then the spool request, then the status; the same grant again
    // answers the status.
    let remove = rig.grant_remove(&install.grant);
    let signed = rig.sign(&remove);
    let answer = side.remove(&signed).await;
    assert_eq!(answer.status, 200);
    assert_eq!(json(&answer)["state"], "queued");
    assert_eq!(entry(&rig, &remove.grant).unwrap()["state"], "accepted");
    assert!(
        spool_files(&rig).contains(&format!("{}.json", remove.grant)),
        "{:?}",
        spool_files(&rig)
    );
    assert_eq!(side.remove(&signed).await.status, 200);
    assert_eq!(entries(&rig), 2);
}

#[tokio::test]
async fn the_move_forward_waits_for_a_ready_install_and_copies_only_allowed_headers() {
    let rig = rig();
    let answer = Arc::new(AtomicU16::new(200));
    let (target, seen) = stand_in(answer.clone()).await;
    let side = side_for(&rig, RunnerKind::Docker, target).await;
    let move_headers = |extra: &[(&str, &str)]| {
        let mut h: Vec<(String, String)> = vec![
            ("content-type".into(), "application/json".into()),
            ("x-wrapt-move-mac".into(), "request-mac".into()),
            ("x-wrapt-move-seq".into(), "7".into()),
        ];
        h.extend(extra.iter().map(|(n, v)| ((*n).into(), (*v).into())));
        h
    };
    let call = |path: &'static str, headers: Vec<(String, String)>| {
        let client = side.client.clone();
        async move {
            client
                .request("POST", path, &headers, br#"{"x":1}"#.to_vec().into())
                .await
                .unwrap()
        }
    };
    // No install at all.
    let refused = call("/agent/v1/move/hello", move_headers(&[])).await;
    assert_eq!(refused.status, 409);
    assert_eq!(json(&refused)["reason"], "not_ready");
    // An accepted install that is not ready yet.
    let install = rig.grant_install();
    assert_eq!(side.install(&rig.sign(&install)).await.status, 200);
    set_state(&rig, &install, InstallState::Starting);
    assert_eq!(
        call("/agent/v1/move/hello", move_headers(&[])).await.status,
        409
    );
    assert!(seen.lock().unwrap().is_empty());
    // Ready (the helper says so; the agent holds the verified grant).
    set_state(&rig, &install, InstallState::Ready);
    let forwarded = call(
        "/agent/v1/move/receives/r1:ready?x=1",
        move_headers(&[
            ("authorization", "Bearer not-a-real-token"),
            ("cookie", "session=1"),
            ("x-evil", "1"),
            ("host", "evil.example"),
        ]),
    )
    .await;
    assert_eq!(forwarded.status, 200);
    assert_eq!(forwarded.body.as_ref(), b"{\"ok\":true}");
    // The answer is relayed with the same allow-list.
    assert_eq!(forwarded.header("content-type"), Some("application/json"));
    assert_eq!(
        forwarded.header("x-wrapt-move-answer-mac"),
        Some("answer-mac")
    );
    assert!(forwarded.header("set-cookie").is_none());
    assert!(forwarded.header("x-internal").is_none());
    {
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        let request = &seen[0];
        assert_eq!(request.method, "POST");
        assert!(
            request.uri.ends_with("/api/move/v1/receives/r1:ready?x=1"),
            "{}",
            request.uri
        );
        assert_eq!(request.body, br#"{"x":1}"#);
        let names: Vec<&str> = request.headers.iter().map(|(n, _)| n.as_str()).collect();
        for forbidden in ["authorization", "cookie", "x-evil"] {
            assert!(!names.contains(&forbidden), "{forbidden}: {names:?}");
        }
        let host = request.headers.iter().find(|(n, _)| n == "host").unwrap();
        assert_eq!(host.1, target.to_string());
        assert!(names.contains(&"x-wrapt-move-mac"));
        assert!(names.contains(&"x-wrapt-move-seq"));
        assert!(names.contains(&"content-type"));
    }
    // Any other path, and anything that climbs out of the move routes, is a 404 and reaches
    // nothing.
    for path in [
        "/agent/v1/movex",
        "/agent/v1/move",
        "/agent/v1/move/",
        "/agent/v1/move/../health",
        "/agent/v1/move/a/../../health",
        "/agent/v1/move/%2e%2e/health",
        "/agent/v1/other/hello",
    ] {
        let answer = call(path, move_headers(&[])).await;
        assert_eq!(answer.status, 404, "{path}");
    }
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn after_a_forwarded_successful_commit_the_removal_is_refused() {
    let rig = rig();
    let answer = Arc::new(AtomicU16::new(500));
    let (target, seen) = stand_in(answer.clone()).await;
    let side = side_for(&rig, RunnerKind::Docker, target).await;
    let install = rig.grant_install();
    assert_eq!(side.install(&rig.sign(&install)).await.status, 200);
    set_state(&rig, &install, InstallState::Ready);
    let commit = |client: AgentClient| async move {
        client
            .request(
                "POST",
                "/agent/v1/move/receives/r1:commit",
                &[("content-type".into(), "application/json".into())],
                br#"{"bundle_id":"b","ready_mac":"m"}"#.to_vec().into(),
            )
            .await
            .unwrap()
    };
    // A commit the target refused is not a commit: removal still works.
    assert_eq!(commit(side.client.clone()).await.status, 500);
    assert_eq!(
        entry(&rig, &install.grant).unwrap()["commit_forwarded"],
        false
    );
    // Another request that is not a commit does not count either.
    answer.store(200, Ordering::SeqCst);
    let status = side
        .client
        .request("GET", "/agent/v1/move/status", &[], Vec::new().into())
        .await
        .unwrap();
    assert_eq!(status.status, 200);
    assert_eq!(
        entry(&rig, &install.grant).unwrap()["commit_forwarded"],
        false
    );
    // The commit went through with a 2xx: recorded.
    assert_eq!(commit(side.client.clone()).await.status, 200);
    assert_eq!(seen.lock().unwrap().len(), 3);
    assert_eq!(
        entry(&rig, &install.grant).unwrap()["commit_forwarded"],
        true
    );
    let remove = rig.grant_remove(&install.grant);
    let refused = side.remove(&rig.sign(&remove)).await;
    assert_eq!(refused.status, 409);
    assert_eq!(json(&refused)["reason"], "remove_refused");
    assert!(entry(&rig, &remove.grant).is_none());
    // It stays recorded after a restart.
    let restarted = side_for(&rig, RunnerKind::Docker, target).await;
    let refused = restarted.remove(&rig.sign(&remove)).await;
    assert_eq!(json(&refused)["reason"], "remove_refused");
}

// ---- the link: the agent stream opens on a confirmed version 3 link ----

struct AgentPolicy {
    control: SocketAddr,
    opened: mpsc::UnboundedSender<tokio::io::DuplexStream>,
    count: AtomicUsize,
    /// Wrapt's live view of the pairing: `/agent` is refused (`403`) until it is confirmed.
    confirmed: AtomicBool,
    /// How many times a runner asked for `/agent`.
    attempts: AtomicUsize,
}

#[async_trait::async_trait]
impl StreamPolicy for AgentPolicy {
    fn allow(&self, kind: StreamKind) -> bool {
        if kind == StreamKind::Agent {
            self.attempts.fetch_add(1, Ordering::SeqCst);
            return self.confirmed.load(Ordering::SeqCst);
        }
        true
    }
    async fn connect(&self, kind: StreamKind) -> std::io::Result<Box<dyn LinkIo>> {
        match kind {
            StreamKind::Control => Ok(Box::new(TcpStream::connect(self.control).await?)),
            StreamKind::Agent => {
                let (ours, theirs) = tokio::io::duplex(1 << 20);
                self.count.fetch_add(1, Ordering::SeqCst);
                let _ = self.opened.send(theirs);
                Ok(Box::new(ours))
            }
            _ => Err(std::io::ErrorKind::PermissionDenied.into()),
        }
    }
}

async fn core() -> fake_core::FakeCore {
    let core = fake_core::FakeCore::start(fixtures::command()).await;
    core.data.lock().unwrap().pairing.pairing_id = PAIRING.into();
    core.data.lock().unwrap().profiles.insert(
        "pair-1".into(),
        wrapt_threads_api::internal::RunnerProfileView {
            name: "pair-1".into(),
            kind: "docker".into(),
            config: serde_json::json!({"host": "unix:///fake-docker.sock"}),
            secret_refs: serde_json::json!({}),
            capabilities: serde_json::json!({}),
            backend_identity: Some("docker:FAKE:DAEMON:0001".into()),
            enabled: true,
            implicit: false,
            cross_thread: "shared".into(),
            acknowledgement_missing: false,
            epoch: None,
            version: 1,
        },
    );
    core
}

/// The confirmed state of the rig's machine: a pairing with a link, the account token (the rig
/// wrote it) and the runner description.
fn confirm(rig: &Rig, wrapt_key: &LinkKey, direction: LinkDirection, core_url: &str, moved: bool) {
    let link = LinkInfo {
        direction,
        wrapt_key: wrapt_key.public_key().to_openssh(),
    };
    let moved = moved.then(|| MovedRecord {
        from: "https://old.example".into(),
        at: NOW,
        local_certificate: true,
    });
    let pairing = PairingFile {
        method: "token".into(),
        core_url: core_url.into(),
        pairing_id: PAIRING.into(),
        joined_at: NOW - 1000,
        link: Some(link.clone()),
        moved: moved.clone(),
        acknowledged_at: Some(NOW - 900),
    };
    let runner = RunnerFile {
        profile: "pair-1".into(),
        core_url: core_url.into(),
        thread_core_url: "http://127.0.0.1:1".into(),
        thread_console_addr: "127.0.0.1:1".into(),
        link: Some(link),
        moved,
    };
    std::fs::write(
        rig.env.state.join("pairing.json"),
        serde_json::to_vec(&pairing).unwrap(),
    )
    .unwrap();
    std::fs::write(
        rig.env.state.join("runner.json"),
        serde_json::to_vec(&runner).unwrap(),
    )
    .unwrap();
}

struct Running {
    events: mpsc::UnboundedReceiver<AgentEvent>,
    stop: watch::Sender<bool>,
    task: JoinHandle<Result<AgentEnd, CliError>>,
    _runtime: tempfile::TempDir,
}

fn start_agent(rig: &Rig, home: HomeTuning) -> Running {
    let runtime = tempfile::tempdir().unwrap();
    let argv: Vec<String> = [
        "wrapt-sandbox",
        "--docker-host",
        "unix:///fake-docker.sock",
        "runner",
        "run",
        "--state-dir",
        rig.env.state.to_str().unwrap(),
        "--runtime-dir",
        runtime.path().to_str().unwrap(),
        "--pair-listen",
        "127.0.0.1:0",
        "--forward-ip",
        "127.0.0.1",
    ]
    .map(String::from)
    .to_vec();
    let command = Command::try_parse_from(argv).unwrap();
    let settings = AgentSettings::from_command(&command).unwrap();
    let (tx, events) = mpsc::unbounded_channel();
    let tuning = AgentTuning {
        events: Some(tx),
        poll_initial: Duration::from_millis(20),
        poll_max: Duration::from_millis(40),
        code_refresh: Duration::from_millis(40),
        hello_interval: Duration::ZERO,
        advertise: false,
        core_forward_port: 0,
        console_forward_port: 0,
        link_backoff: Backoff::with_millis(20, 50, 100_000),
        forward_retry: Duration::from_millis(40),
        home,
        ..AgentTuning::default()
    };
    let (stop, stopped) = watch::channel(false);
    let docker = FakeDocker::default();
    let task = tokio::spawn(async move {
        runner_agent::run_agent(
            &command,
            settings,
            tuning,
            move |_host| {
                let docker = docker.clone();
                async move { Ok(docker) }
            },
            stopped,
        )
        .await
    });
    Running {
        events,
        stop,
        task,
        _runtime: runtime,
    }
}

impl Running {
    async fn event<T>(&mut self, what: &str, want: impl Fn(&AgentEvent) -> Option<T>) -> T {
        tokio::time::timeout(Duration::from_secs(30), async {
            while let Some(event) = self.events.recv().await {
                if let Some(found) = want(&event) {
                    return found;
                }
            }
            panic!("the agent ended before: {what}");
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for: {what}"))
    }
    async fn finish(self) {
        self.stop.send_replace(true);
        tokio::time::timeout(Duration::from_secs(30), self.task)
            .await
            .expect("the agent stops")
            .unwrap()
            .unwrap();
    }
}

struct Linked {
    rig: Rig,
    core: fake_core::FakeCore,
    running: Running,
    policy: Arc<AgentPolicy>,
    opened: mpsc::UnboundedReceiver<tokio::io::DuplexStream>,
    _link: WraptLink,
}

/// A confirmed machine that Wrapt dials with the given link versions and verdict.
async fn linked(versions: &[u16], verdict: PairingCheck, confirmed: bool) -> Linked {
    let rig = rig();
    let core = core().await;
    // The rig's own Wrapt key is the one the grants are signed with: pin it.
    let key = &rig.wrapt_key;
    confirm(&rig, key, LinkDirection::WraptDials, "", false);
    let (tx, opened) = mpsc::unbounded_channel();
    let control: SocketAddr = core.url.trim_start_matches("http://").parse().unwrap();
    let policy = Arc::new(AgentPolicy {
        control,
        opened: tx,
        count: AtomicUsize::new(0),
        confirmed: AtomicBool::new(confirmed),
        attempts: AtomicUsize::new(0),
    });
    let mut running = start_agent(&rig, tuning(&rig, nowhere()));
    let addr = running
        .event("the link service", |e| match e {
            AgentEvent::LinkStarted(addr) => Some(*addr),
            _ => None,
        })
        .await
        .expect("it serves the link");
    let machine = std::fs::read_to_string(rig.env.state.join("machine_key.pub")).unwrap();
    let pinned = PeerKey::from_openssh(machine.trim()).unwrap();
    let tls = dial_tls(addr, client_config(key, pinned).unwrap(), HANDSHAKE_TIMEOUT)
        .await
        .unwrap();
    let peer = peer_key_of(tls.get_ref().1).unwrap();
    let link = wrapt_start(
        tls,
        peer,
        versions,
        move |_preface: Preface, _| async move { verdict },
        policy.clone(),
    )
    .await
    .unwrap();
    Linked {
        rig,
        core,
        running,
        policy,
        opened,
        _link: link,
    }
}

impl Linked {
    /// The control loop talks through the link: the link is working.
    async fn control_works(&self) {
        until("a poll through the link", || {
            self.core
                .records()
                .iter()
                .any(|r| r.path.ends_with("/commands"))
                .then_some(())
        })
        .await;
    }
}

#[tokio::test]
async fn the_agent_opens_the_agent_stream_on_a_confirmed_v3_link_and_serves_the_routes() {
    let mut linked = linked(&[1, 2, 3], PairingCheck::Confirmed, true).await;
    let stream = tokio::time::timeout(Duration::from_secs(30), linked.opened.recv())
        .await
        .expect("the agent opens its stream")
        .unwrap();
    let client = AgentClient::connect(stream).await.unwrap();
    let answer = client
        .request("GET", "/agent/v1/home", &[], Vec::new().into())
        .await
        .unwrap();
    assert_eq!(answer.status, 200);
    let capability: HomeCapability = serde_json::from_slice(&answer.body).unwrap();
    assert_eq!(
        capability,
        HomeCapability::Available {
            fingerprint: linked.rig.fingerprint.clone(),
            os: "ubuntu-24.04".into(),
            kind: "docker".into()
        }
    );
    // A grant over the link is verified by the agent: a changed byte is refused.
    let mut signed = linked.rig.sign(&linked.rig.grant_install());
    signed.grant = signed.grant.replace("srv-1", "srv-2");
    let answer = client
        .request(
            "POST",
            "/agent/v1/home/installs",
            &[],
            serde_json::to_vec(&signed).unwrap().into(),
        )
        .await
        .unwrap();
    assert_eq!(
        answer.status,
        403,
        "{}",
        String::from_utf8_lossy(&answer.body)
    );
    assert_eq!(json(&answer)["reason"], "grant_signature");
    assert_eq!(linked.policy.count.load(Ordering::SeqCst), 1);
    linked.running.finish().await;
}

#[tokio::test]
async fn the_agent_stream_is_opened_again_after_wrapt_drops_it() {
    let mut linked = linked(&[1, 2, 3], PairingCheck::Confirmed, true).await;
    // Every wait is bounded: a runner that never opens its stream fails the test, not hangs it.
    let first = tokio::time::timeout(Duration::from_secs(30), linked.opened.recv())
        .await
        .expect("the agent opens its stream")
        .unwrap();
    let client = tokio::time::timeout(Duration::from_secs(30), AgentClient::connect(first))
        .await
        .expect("the handshake finishes")
        .unwrap();
    client.close();
    let second = tokio::time::timeout(Duration::from_secs(30), linked.opened.recv())
        .await
        .expect("the agent opens it again")
        .unwrap();
    let client = AgentClient::connect(second).await.unwrap();
    let answer = client
        .request("GET", "/agent/v1/home", &[], Vec::new().into())
        .await
        .unwrap();
    assert_eq!(answer.status, 200);
    assert!(linked.policy.count.load(Ordering::SeqCst) >= 2);
    linked.running.finish().await;
}

#[tokio::test]
async fn the_agent_stream_is_never_opened_on_a_version_2_link() {
    let linked = linked(&[1, 2], PairingCheck::Confirmed, true).await;
    linked.control_works().await;
    assert_eq!(linked.policy.count.load(Ordering::SeqCst), 0);
    linked.running.finish().await;
}

#[tokio::test]
async fn while_the_pairing_is_pending_wrapt_refuses_the_agent_stream_and_it_opens_once_confirmed() {
    let mut linked = linked(&[1, 2, 3], PairingCheck::Pending, false).await;
    linked.control_works().await;
    // Wrapt refuses `/agent` while pending; the runner keeps asking on its backoff.
    until("a second request for the agent stream", || {
        (linked.policy.attempts.load(Ordering::SeqCst) >= 2).then_some(())
    })
    .await;
    assert_eq!(linked.policy.count.load(Ordering::SeqCst), 0);
    // Wrapt updates the pairing on the live link (no reconnect): the next request opens it.
    linked.policy.confirmed.store(true, Ordering::SeqCst);
    let stream = tokio::time::timeout(Duration::from_secs(30), linked.opened.recv())
        .await
        .expect("the stream opens after the confirmation")
        .unwrap();
    let client = AgentClient::connect(stream).await.unwrap();
    let answer = client
        .request("GET", "/agent/v1/home", &[], Vec::new().into())
        .await
        .unwrap();
    assert_eq!(answer.status, 200);
    assert_eq!(linked.policy.count.load(Ordering::SeqCst), 1);
    linked.running.finish().await;
}

// ---- D7: the machine dials the Wrapt it hosts on loopback ----

#[derive(Debug, Clone, PartialEq, Eq)]
struct Upgrade {
    sni: Option<String>,
    host: String,
    path: String,
    upgrade: String,
}

/// A TLS stand-in for the Wrapt that moved to the machine: records the server name and the
/// upgrade request. It presents a self-signed certificate (the outer certificate is not
/// checked for a machine's own Wrapt; the inner pinned TLS decides).
async fn tls_stand_in() -> (u16, Arc<Mutex<Vec<Upgrade>>>, Arc<AtomicUsize>) {
    use hyper::{Request, Response, body::Bytes, service::service_fn};
    use hyper_util::rt::TokioIo;
    let _ = rustls::crypto::ring::default_provider().install_default();
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = rcgen::CertificateParams::new(vec!["wrapt-home.example".to_string()])
        .unwrap()
        .self_signed(&key)
        .unwrap();
    let config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
        )
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen: Arc<Mutex<Vec<Upgrade>>> = Arc::default();
    let accepted = Arc::new(AtomicUsize::new(0));
    let (log, count) = (seen.clone(), accepted.clone());
    tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                return;
            };
            count.fetch_add(1, Ordering::SeqCst);
            let (acceptor, log) = (acceptor.clone(), log.clone());
            tokio::spawn(async move {
                let Ok(tls) = acceptor.accept(tcp).await else {
                    return;
                };
                let sni = tls.get_ref().1.server_name().map(str::to_owned);
                let svc = service_fn(move |req: Request<hyper::body::Incoming>| {
                    let (log, sni) = (log.clone(), sni.clone());
                    async move {
                        let header = |name: &str| {
                            req.headers()
                                .get(name)
                                .and_then(|v| v.to_str().ok())
                                .unwrap_or_default()
                                .to_owned()
                        };
                        log.lock().unwrap().push(Upgrade {
                            sni,
                            host: header("host"),
                            path: req.uri().path().to_owned(),
                            upgrade: header("upgrade"),
                        });
                        Ok::<_, std::convert::Infallible>(
                            Response::builder()
                                .status(404)
                                .body(http_body_util::Full::new(Bytes::new()))
                                .unwrap(),
                        )
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(tls), svc)
                    .await;
            });
        }
    });
    (port, seen, accepted)
}

/// Accepts a machine's accepted install: the agent's grant, then the helper says `ready`.
async fn ready_install(rig: &Rig) -> HomeGrant {
    let side = side(rig).await;
    let grant = rig.grant_install();
    assert_eq!(side.install(&rig.sign(&grant)).await.status, 200);
    set_state(rig, &grant, InstallState::Ready);
    grant
}

#[tokio::test]
async fn told_moved_to_its_own_install_the_machine_dials_loopback_with_that_server_name() {
    let rig = rig();
    let grant = ready_install(&rig).await;
    assert_eq!(grant.domain.as_deref(), Some("wrapt-home.example"));
    let (port, seen, _accepted) = tls_stand_in().await;
    // After the move: the persisted `moved {to, runner_dials}` names the machine's own domain,
    // which does not resolve anywhere: only the loopback override can reach the stand-in.
    let to = format!("https://wrapt-home.example:{port}");
    confirm(
        &rig,
        &LinkKey::generate(),
        LinkDirection::RunnerDials,
        &to,
        true,
    );
    let mut home = tuning(&rig, nowhere());
    home.loopback_port = port;
    let running = start_agent(&rig, home);
    let upgrade = until("the upgrade request on loopback", || {
        seen.lock().unwrap().first().cloned()
    })
    .await;
    assert_eq!(upgrade.sni.as_deref(), Some("wrapt-home.example"));
    assert_eq!(upgrade.host, format!("wrapt-home.example:{port}"));
    assert_eq!(upgrade.path, "/api/internal/runner-link/v1");
    assert_eq!(upgrade.upgrade, "wrapt-link");
    running.finish().await;
}

/// The notice of a move over the link never says the certificate is local: the persisted move
/// says `local_certificate: false`.
fn certificate_not_local(rig: &Rig) {
    for name in ["pairing.json", "runner.json"] {
        let path = rig.env.state.join(name);
        let mut file: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        file["moved"]["local_certificate"] = serde_json::json!(false);
        std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
    }
}

#[tokio::test]
async fn the_loopback_dial_does_not_judge_the_outer_certificate_even_when_the_move_did_not_say_it_is_local()
 {
    let rig = rig();
    let grant = ready_install(&rig).await;
    assert_eq!(grant.domain.as_deref(), Some("wrapt-home.example"));
    // The machine's own stack answers with a certificate no public authority signed (a home
    // network's own authority), and the notice carried `local_certificate: false`.
    let (port, seen, _accepted) = tls_stand_in().await;
    let to = format!("https://wrapt-home.example:{port}");
    confirm(
        &rig,
        &LinkKey::generate(),
        LinkDirection::RunnerDials,
        &to,
        true,
    );
    certificate_not_local(&rig);
    let mut home = tuning(&rig, nowhere());
    home.loopback_port = port;
    let running = start_agent(&rig, home);
    let upgrade = until("the upgrade request on loopback", || {
        seen.lock().unwrap().first().cloned()
    })
    .await;
    assert_eq!(upgrade.sni.as_deref(), Some("wrapt-home.example"));
    assert_eq!(upgrade.path, "/api/internal/runner-link/v1");
    running.finish().await;
}

#[tokio::test]
async fn told_moved_to_any_other_address_the_machine_dials_it_as_before() {
    let rig = rig();
    let _grant = ready_install(&rig).await;
    let (loopback_port, loopback_seen, loopback_accepted) = tls_stand_in().await;
    // A plain stand-in for the other Wrapt (a loopback URL is allowed over http).
    let answer = Arc::new(AtomicU16::new(404));
    let (other, other_seen) = stand_in(answer).await;
    confirm(
        &rig,
        &LinkKey::generate(),
        LinkDirection::RunnerDials,
        &format!("http://{other}"),
        true,
    );
    let mut home = tuning(&rig, nowhere());
    home.loopback_port = loopback_port;
    let running = start_agent(&rig, home);
    let request = until("a dial to the other address", || {
        let seen = other_seen.lock().unwrap();
        seen.first()
            .map(|r| (r.method.clone(), r.uri.clone(), r.headers.clone()))
    })
    .await;
    assert_eq!(request.0, "GET");
    assert!(
        request.1.ends_with("/api/internal/runner-link/v1"),
        "{}",
        request.1
    );
    assert_eq!(loopback_accepted.load(Ordering::SeqCst), 0);
    assert!(loopback_seen.lock().unwrap().is_empty());
    running.finish().await;
}

// ---- OV4g4 D1a: the machine learns Wrapt left it, only from the install's own Wrapt ----

/// A Wrapt that answers `moved {to}` on its upgrade route: over TLS (the loopback dial of the
/// machine's own install) or plain http (a public dial). Records what every answer returned and
/// the agent's entry of `watch` at the moment the answer was acknowledged.
struct MovedServer {
    port: u16,
    outcomes: Arc<Mutex<Vec<MovedOutcome>>>,
    at_ack: Arc<Mutex<Vec<Option<serde_json::Value>>>>,
    accepted: Arc<AtomicUsize>,
}

fn same_key(key: &LinkKey) -> LinkKey {
    LinkKey::from_pkcs8_der(&key.to_pkcs8_der()).unwrap()
}

async fn moved_server(
    key: &LinkKey,
    to: impl Fn(u16) -> String,
    outer_tls: bool,
    watch: PathBuf,
) -> MovedServer {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let notice = MovedNotice {
        to: to(port),
        direction: MovedDirection::RunnerDials,
        local_certificate: false,
    };
    let acceptor = outer_tls.then(|| {
        let outer = rcgen::KeyPair::generate().unwrap();
        let cert = rcgen::CertificateParams::new(vec!["wrapt-home.example".to_string()])
            .unwrap()
            .self_signed(&outer)
            .unwrap();
        let config = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.der().clone()],
                rustls::pki_types::PrivatePkcs8KeyDer::from(outer.serialize_der()).into(),
            )
            .unwrap();
        tokio_rustls::TlsAcceptor::from(Arc::new(config))
    });
    let server = MovedServer {
        port,
        outcomes: Arc::default(),
        at_ack: Arc::default(),
        accepted: Arc::default(),
    };
    let (outcomes, at_ack, accepted) = (
        server.outcomes.clone(),
        server.at_ack.clone(),
        server.accepted.clone(),
    );
    let key = Arc::new(same_key(key));
    tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                return;
            };
            accepted.fetch_add(1, Ordering::SeqCst);
            let (acceptor, key, notice, watch) =
                (acceptor.clone(), key.clone(), notice.clone(), watch.clone());
            let (outcomes, at_ack) = (outcomes.clone(), at_ack.clone());
            tokio::spawn(async move {
                if let Some(acceptor) = acceptor {
                    let Ok(tls) = acceptor.accept(tcp).await else {
                        return;
                    };
                    serve_moved(tls, key, notice, watch, outcomes, at_ack).await;
                } else {
                    serve_moved(tcp, key, notice, watch, outcomes, at_ack).await;
                }
            });
        }
    });
    server
}

async fn serve_moved<IO>(
    io: IO,
    key: Arc<LinkKey>,
    notice: MovedNotice,
    watch: PathBuf,
    outcomes: Arc<Mutex<Vec<MovedOutcome>>>,
    at_ack: Arc<Mutex<Vec<Option<serde_json::Value>>>>,
) where
    IO: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    use http_body_util::Full;
    use hyper::{Request, Response, body::Bytes, service::service_fn};
    use hyper_util::rt::TokioIo;
    let svc = service_fn(move |mut req: Request<hyper::body::Incoming>| {
        let (key, notice, watch) = (key.clone(), notice.clone(), watch.clone());
        let (outcomes, at_ack) = (outcomes.clone(), at_ack.clone());
        async move {
            let on = hyper::upgrade::on(&mut req);
            tokio::spawn(async move {
                let Ok(up) = on.await else { return };
                let Ok((tls, peer)) =
                    tls_accept(TokioIo::new(up), server_config_any_ed25519(&key).unwrap()).await
                else {
                    return;
                };
                let outcome = wrapt_answer_moved(tls, peer, notice, |_p, _k| async {
                    PairingCheck::Confirmed
                })
                .await;
                if let Ok(outcome) = outcome {
                    // Read when the acknowledgement has come: the mark must already be there.
                    let entry = std::fs::read(&watch)
                        .ok()
                        .and_then(|b| serde_json::from_slice(&b).ok());
                    at_ack.lock().unwrap().push(entry);
                    outcomes.lock().unwrap().push(outcome);
                }
            });
            Ok::<_, std::convert::Infallible>(
                Response::builder()
                    .status(101)
                    .header("connection", "upgrade")
                    .header("upgrade", "wrapt-link")
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
            )
        }
    });
    let _ = hyper::server::conn::http1::Builder::new()
        .serve_connection(TokioIo::new(io), svc)
        .with_upgrades()
        .await;
}

fn pairing_core_url(rig: &Rig) -> String {
    let file: serde_json::Value =
        serde_json::from_slice(&std::fs::read(rig.env.state.join("pairing.json")).unwrap())
            .unwrap();
    file["core_url"].as_str().unwrap().to_owned()
}

fn move_hello(side: &Side) -> impl std::future::Future<Output = AgentResponse> + use<> {
    let client = side.client.clone();
    async move {
        client
            .request(
                "POST",
                "/agent/v1/move/hello",
                &[
                    ("content-type".into(), "application/json".into()),
                    ("x-wrapt-move-mac".into(), "request-mac".into()),
                    ("x-wrapt-move-seq".into(), "7".into()),
                ],
                br#"{"x":1}"#.to_vec().into(),
            )
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn a_moved_answer_on_the_loopback_dial_of_an_install_marks_it_left_before_the_ack() {
    let rig = rig();
    let grant = ready_install(&rig).await;
    let own = |port: u16| format!("https://wrapt-home.example:{port}");
    let server = moved_server(&rig.wrapt_key, own, true, entry_path(&rig, &grant.grant)).await;
    let to = own(server.port);
    confirm(
        &rig,
        &same_key(&rig.wrapt_key),
        LinkDirection::RunnerDials,
        &to,
        true,
    );
    let mut home = tuning(&rig, nowhere());
    home.loopback_port = server.port;
    let running = start_agent(&rig, home);
    until("the moved answer acknowledged", || {
        (!server.at_ack.lock().unwrap().is_empty()).then_some(())
    })
    .await;
    // At the moment of the acknowledgement the mark was already written.
    let seen = server.at_ack.lock().unwrap()[0].clone().expect("an entry");
    assert!(seen["left_at"].is_i64(), "{seen}");
    assert!(matches!(
        server.outcomes.lock().unwrap()[0],
        MovedOutcome::Acked { .. }
    ));
    // The persisted move is what the notice said.
    assert_eq!(pairing_core_url(&rig), to);
    // The loopback dial and the move forward leave the install that Wrapt left alone.
    let connections = server.accepted.load(Ordering::SeqCst);
    for _ in 0..20 {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(server.accepted.load(Ordering::SeqCst), connections);
    let side = side(&rig).await;
    let refused = move_hello(&side).await;
    assert_eq!(refused.status, 409);
    assert_eq!(json(&refused)["reason"], "not_ready");
    // An install accepted after the mark has none.
    let later = rig.grant_install();
    assert_eq!(side.install(&rig.sign(&later)).await.status, 200);
    assert!(entry(&rig, &later.grant).unwrap().get("left_at").is_none());
    running.finish().await;
}

#[tokio::test]
async fn a_moved_answer_on_a_public_dial_marks_nothing() {
    let rig = rig();
    let grant = ready_install(&rig).await;
    // The source Wrapt, reached on its own address, tells the runner the promoted machine's
    // address; that notice is not the answer of the install's Wrapt.
    let (loopback_port, _seen, _accepted) = tls_stand_in().await;
    let server = moved_server(
        &rig.wrapt_key,
        move |_| format!("https://wrapt-home.example:{loopback_port}"),
        false,
        entry_path(&rig, &grant.grant),
    )
    .await;
    confirm(
        &rig,
        &same_key(&rig.wrapt_key),
        LinkDirection::RunnerDials,
        &format!("http://127.0.0.1:{}", server.port),
        false,
    );
    let mut home = tuning(&rig, nowhere());
    home.loopback_port = loopback_port;
    let running = start_agent(&rig, home);
    until("the moved answer acknowledged", || {
        (!server.at_ack.lock().unwrap().is_empty()).then_some(())
    })
    .await;
    assert!(
        server.at_ack.lock().unwrap()[0]
            .as_ref()
            .unwrap()
            .get("left_at")
            .is_none()
    );
    assert_eq!(
        pairing_core_url(&rig),
        format!("https://wrapt-home.example:{loopback_port}")
    );
    // Even after the runner dialled the promoted install on loopback, nothing is marked.
    for _ in 0..10 {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(entry(&rig, &grant.grant).unwrap().get("left_at").is_none());
    assert_eq!(move_hello(&side(&rig).await).await.status, 502);
    running.finish().await;
}

#[tokio::test]
async fn a_promotion_notice_over_the_listener_twice_and_at_once_marks_nothing() {
    let rig = rig();
    let grant = ready_install(&rig).await;
    let (loopback_port, seen, _accepted) = tls_stand_in().await;
    confirm(&rig, &rig.wrapt_key, LinkDirection::WraptDials, "", false);
    let mut home = tuning(&rig, nowhere());
    home.loopback_port = loopback_port;
    let mut running = start_agent(&rig, home);
    let addr = running
        .event("the link service", |e| match e {
            AgentEvent::LinkStarted(addr) => Some(*addr),
            _ => None,
        })
        .await
        .expect("it serves the link");
    let machine = std::fs::read_to_string(rig.env.state.join("machine_key.pub")).unwrap();
    let to = format!("https://wrapt-home.example:{loopback_port}");
    let tell = || {
        let key = same_key(&rig.wrapt_key);
        let pinned = PeerKey::from_openssh(machine.trim()).unwrap();
        let notice = MovedNotice {
            to: to.clone(),
            direction: MovedDirection::RunnerDials,
            local_certificate: false,
        };
        async move {
            let tls = dial_tls(
                addr,
                client_config(&key, pinned).unwrap(),
                HANDSHAKE_TIMEOUT,
            )
            .await
            .ok()?;
            let peer = peer_key_of(tls.get_ref().1).unwrap();
            wrapt_answer_moved(tls, peer, notice, |_p, _k| async {
                PairingCheck::Confirmed
            })
            .await
            .ok()
        }
    };
    let (first, second) = tokio::join!(tell(), tell());
    assert!(
        [first, second]
            .iter()
            .flatten()
            .any(|o| matches!(o, MovedOutcome::Acked { .. }))
    );
    // And a third, after both.
    let _ = tell().await;
    // The runner followed to the promoted install and dialled it on loopback.
    until("the dial of the promoted install", || {
        seen.lock().unwrap().first().cloned()
    })
    .await;
    assert_eq!(pairing_core_url(&rig), to);
    for _ in 0..10 {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(entry(&rig, &grant.grant).unwrap().get("left_at").is_none());
    running.finish().await;
}

// ---- the agent's home state writes wait for the runner state lock ----

/// Holds the state lock on a std thread until `release` is sent; returns once it is held.
fn hold_state_lock(
    paths: &wrapt_sandbox::runner_agent::state::Paths,
) -> (std::sync::mpsc::Sender<()>, std::thread::JoinHandle<()>) {
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let paths = paths.clone();
    let thread = std::thread::spawn(move || {
        let _guard = paths.lock_state();
        held_tx.send(()).unwrap();
        let _ = release_rx.recv();
    });
    held_rx.recv().unwrap();
    (release_tx, thread)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn home_accept_waits_for_the_state_lock() {
    let rig = rig();
    let paths =
        wrapt_sandbox::runner_agent::state::Paths::new(&rig.env.state, &rig.env.state.join("run"));
    let agent = HomeAgent::new(
        &rig.env.state,
        RunnerKind::Docker,
        &tuning(&rig, nowhere()),
        fixed_clock(),
        &paths,
    );
    let (a, b) = tokio::io::duplex(1 << 20);
    tokio::spawn(serve_agent(a, agent.clone()));
    let side = Side {
        agent,
        client: AgentClient::connect(b).await.unwrap(),
    };
    let grant = rig.grant_install();
    let signed = rig.sign(&grant);
    let (release, thread) = hold_state_lock(&paths);
    let mut post = tokio::spawn(async move { side.install(&signed).await.status });
    // Not a latency gate: the write cannot finish while the lock is held, however long we look.
    assert!(
        tokio::time::timeout(Duration::from_millis(300), &mut post)
            .await
            .is_err(),
        "the accept finished while the state lock was held"
    );
    assert!(entry(&rig, &grant.grant).is_none());
    assert!(spool_files(&rig).is_empty());
    release.send(()).unwrap();
    thread.join().unwrap();
    assert_eq!(post.await.unwrap(), 200);
    assert!(entry(&rig, &grant.grant).is_some());
    assert_eq!(spool_files(&rig), vec![format!("{}.json", grant.grant)]);
}

#[tokio::test]
async fn home_spool_write_waits_for_the_state_lock() {
    let rig = rig();
    let paths =
        wrapt_sandbox::runner_agent::state::Paths::new(&rig.env.state, &rig.env.state.join("run"));
    let first = side(&rig).await;
    let grant = rig.grant_install();
    assert_eq!(first.install(&rig.sign(&grant)).await.status, 200);
    let spool = rig.spool().join(format!("{}.json", grant.grant));
    std::fs::remove_file(&spool).unwrap();
    let agent = HomeAgent::new(
        &rig.env.state,
        RunnerKind::Docker,
        &tuning(&rig, nowhere()),
        fixed_clock(),
        &paths,
    );
    let (release, thread) = hold_state_lock(&paths);
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let ticker = std::thread::spawn(move || {
        agent.tick();
        done_tx.send(()).unwrap();
    });
    assert!(
        done_rx.recv_timeout(Duration::from_millis(300)).is_err(),
        "the pass finished while the state lock was held"
    );
    assert!(!spool.exists());
    release.send(()).unwrap();
    thread.join().unwrap();
    done_rx.recv().unwrap();
    ticker.join().unwrap();
    assert!(spool.exists());
}
