#![allow(clippy::unwrap_used, clippy::expect_used)]
//! OV4g2 T1: link version 3, the agent stream, its wire types and the install grant.
//!
//! Waits are bounded; nothing asserts a duration.

use std::{
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use tokio::net::TcpListener;
use wrapt_runner_link::{
    HANDSHAKE_TIMEOUT, LinkError, LinkIo, LinkKey, OpenError, PairingCheck, Preface,
    SUPPORTED_VERSIONS, StreamKind, StreamPolicy, WraptLink, accept_tls,
    agent::{
        AgentChannels, AgentClient, AgentError, AgentRequest, AgentResponse, GrantContext, GrantOp,
        HomeCapability, HomeGrant, HomeReason, InstallState, InstallStatus, MOVE_PREFIX,
        ROUTE_HOME, ROUTE_HOME_INSTALLS, ROUTE_HOME_REMOVALS, SPOOL_MAX, SignedGrant, SpoolRequest,
        install_status_path, move_forward_headers, parse_install_status_path, serve_agent,
        sign_grant, verify_grant,
    },
    client_config, dial_tls, runner_start, server_config_pinned, wrapt_start,
};

fn seed(n: u8) -> LinkKey {
    LinkKey::from_seed([n; 32])
}

fn preface(versions: &[u16]) -> Preface {
    Preface {
        versions: versions.to_vec(),
        agent: "wrapt-sandbox test".into(),
        pairing: "pairing-1".into(),
    }
}

// ------------------------------------------------------------ version 3

/// A policy that allows only the kinds it is given; `Agent` goes to an [`AgentClient`] kept in
/// the registry under `pairing-1`.
struct AgentPolicy {
    allow_agent: bool,
    channels: Arc<AgentChannels<String>>,
}

#[async_trait::async_trait]
impl StreamPolicy for AgentPolicy {
    fn allow(&self, kind: StreamKind) -> bool {
        kind == StreamKind::Agent && self.allow_agent
    }

    async fn connect(&self, kind: StreamKind) -> std::io::Result<Box<dyn LinkIo>> {
        assert_eq!(kind, StreamKind::Agent);
        let (ours, theirs) = tokio::io::duplex(64 * 1024);
        let client = AgentClient::connect(theirs)
            .await
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        self.channels.insert("pairing-1".to_owned(), client);
        Ok(Box::new(ours))
    }
}

fn policy(allow_agent: bool) -> (Arc<AgentPolicy>, Arc<AgentChannels<String>>) {
    let channels = Arc::new(AgentChannels::new());
    (
        Arc::new(AgentPolicy {
            allow_agent,
            channels: channels.clone(),
        }),
        channels,
    )
}

async fn pair(
    runner_versions: &[u16],
    wrapt_versions: &'static [u16],
    policy: Arc<AgentPolicy>,
) -> (wrapt_runner_link::RunnerLink, u16, WraptLink) {
    let (a, b) = tokio::io::duplex(64 * 1024);
    let peer = seed(1).public_key();
    let wrapt = tokio::spawn(wrapt_start(
        b,
        peer,
        wrapt_versions,
        |_p, _k| async { PairingCheck::Confirmed },
        policy,
    ));
    let (runner, version, _) = runner_start(a, &preface(runner_versions)).await.unwrap();
    (runner, version, wrapt.await.unwrap().unwrap())
}

#[test]
fn the_link_speaks_versions_one_to_three() {
    assert_eq!(SUPPORTED_VERSIONS, &[1, 2, 3]);
}

#[tokio::test]
async fn two_version_3_sides_negotiate_3_and_a_version_2_side_negotiates_2() {
    let (p, _) = policy(true);
    let (runner, version, wrapt) = pair(SUPPORTED_VERSIONS, SUPPORTED_VERSIONS, p).await;
    assert_eq!((version, runner.version(), wrapt.version()), (3, 3, 3));
    let (p, _) = policy(true);
    let (runner, version, wrapt) = pair(SUPPORTED_VERSIONS, &[1, 2], p).await;
    assert_eq!((version, runner.version(), wrapt.version()), (2, 2, 2));
    let (p, _) = policy(true);
    let (runner, version, _) = pair(&[1, 2], SUPPORTED_VERSIONS, p).await;
    assert_eq!((version, runner.version()), (2, 2));
}

#[test]
fn the_agent_path_round_trips() {
    assert_eq!(StreamKind::Agent.path(), "/agent");
    assert_eq!(StreamKind::from_path("/agent"), Some(StreamKind::Agent));
    for kind in [
        StreamKind::Control,
        StreamKind::ThreadCore,
        StreamKind::Console,
        StreamKind::Agent,
    ] {
        assert_eq!(StreamKind::from_path(kind.path()), Some(kind));
    }
    assert_eq!(StreamKind::from_path("/agent/"), None);
}

#[tokio::test]
async fn a_version_2_link_refuses_to_open_agent_on_the_runner_side() {
    let (p, channels) = policy(true);
    let (runner, version, _wrapt) = pair(&[1, 2], SUPPORTED_VERSIONS, p).await;
    assert_eq!(version, 2);
    let err = runner
        .open(StreamKind::Agent)
        .await
        .map(|_| ())
        .unwrap_err();
    assert!(matches!(err, OpenError::VersionTooOld), "{err:?}");
    // Nothing reached Wrapt.
    assert!(channels.get(&"pairing-1".to_owned()).is_none());
    assert!(!runner.is_closed());
}

#[tokio::test]
async fn wrapts_policy_can_refuse_agent_with_403() {
    let (p, _) = policy(false);
    let (runner, version, _wrapt) = pair(SUPPORTED_VERSIONS, SUPPORTED_VERSIONS, p).await;
    assert_eq!(version, 3);
    let err = runner
        .open(StreamKind::Agent)
        .await
        .map(|_| ())
        .unwrap_err();
    assert!(matches!(err, OpenError::Forbidden), "{err:?}");
}

// ------------------------------------------------------------ the channel

async fn echo(request: AgentRequest) -> AgentResponse {
    let mut body = format!("{} {} ", request.method, request.path).into_bytes();
    body.extend_from_slice(&request.body);
    AgentResponse {
        status: 200,
        headers: vec![(
            "x-seen".into(),
            request.header("x-ask").unwrap_or("-").to_owned(),
        )],
        body: body.into(),
    }
}

/// A client wired straight to a served handler over an in-memory pipe.
async fn direct<H>(handler: H) -> AgentClient
where
    H: wrapt_runner_link::agent::AgentHandler,
{
    let (a, b) = tokio::io::duplex(256 * 1024);
    tokio::spawn(serve_agent(a, Arc::new(handler)));
    AgentClient::connect(b).await.unwrap()
}

#[tokio::test]
async fn a_request_reaches_the_handler_and_the_answer_comes_back() {
    let client = direct(echo).await;
    let answer = client
        .request(
            "POST",
            "/agent/v1/home/installs?x=1",
            &[("x-ask".into(), "yes".into())],
            b"payload".to_vec().into(),
        )
        .await
        .unwrap();
    assert_eq!(answer.status, 200);
    assert_eq!(
        &answer.body[..],
        b"POST /agent/v1/home/installs?x=1 payload"
    );
    assert_eq!(answer.header("x-seen"), Some("yes"));
    let answer = client
        .request("GET", "/agent/v1/home", &[], Vec::new().into())
        .await
        .unwrap();
    assert_eq!(&answer.body[..], b"GET /agent/v1/home ");
}

#[tokio::test]
async fn request_bodies_are_capped_at_64_kib_and_8_mib_plus_64_kib_for_moves() {
    let client =
        direct(
            |request: AgentRequest| async move { AgentResponse::json(200, &request.body.len()) },
        )
        .await;
    let at_cap = vec![1u8; 64 * 1024];
    let answer = client
        .request("POST", "/agent/v1/home/installs", &[], at_cap.into())
        .await
        .unwrap();
    assert_eq!(answer.status, 200);
    let over = vec![1u8; 64 * 1024 + 1];
    let answer = client
        .request("POST", "/agent/v1/home/installs", &[], over.clone().into())
        .await
        .unwrap();
    assert_eq!(answer.status, 413);
    // A move part may be larger.
    let answer = client
        .request("PUT", &format!("{MOVE_PREFIX}part/1"), &[], over.into())
        .await
        .unwrap();
    assert_eq!(answer.status, 200);
    let cap = 8 * 1024 * 1024 + 64 * 1024;
    let answer = client
        .request(
            "PUT",
            &format!("{MOVE_PREFIX}part/2"),
            &[],
            vec![0u8; cap].into(),
        )
        .await
        .unwrap();
    assert_eq!(answer.status, 200);
    let answer = client
        .request(
            "PUT",
            &format!("{MOVE_PREFIX}part/3"),
            &[],
            vec![0u8; cap + 1].into(),
        )
        .await
        .unwrap();
    assert_eq!(answer.status, 413);
    // The channel still works after a refusal.
    let answer = client
        .request("GET", "/agent/v1/home", &[], Vec::new().into())
        .await
        .unwrap();
    assert_eq!(answer.status, 200);
}

#[tokio::test]
async fn answers_are_capped_at_64_kib_except_for_moves() {
    let client = direct(|request: AgentRequest| async move {
        AgentResponse {
            status: 200,
            headers: Vec::new(),
            body: vec![7u8; request.header("x-len").unwrap().parse().unwrap()].into(),
        }
    })
    .await;
    let ask = |n: usize| [("x-len".to_owned(), n.to_string())];
    let ok = client
        .request("GET", "/agent/v1/home", &ask(64 * 1024), Vec::new().into())
        .await
        .unwrap();
    assert_eq!(ok.body.len(), 64 * 1024);
    let err = client
        .request(
            "GET",
            "/agent/v1/home",
            &ask(64 * 1024 + 1),
            Vec::new().into(),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, AgentError::TooLarge), "{err:?}");
    let ok = client
        .request(
            "POST",
            &format!("{MOVE_PREFIX}commit"),
            &ask(200 * 1024),
            Vec::new().into(),
        )
        .await
        .unwrap();
    assert_eq!(ok.body.len(), 200 * 1024);
    // The channel is still usable.
    assert!(
        client
            .request("GET", "/agent/v1/home", &ask(1), Vec::new().into())
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn at_most_eight_requests_run_at_once() {
    let now = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let (n, p) = (now.clone(), peak.clone());
    let client = direct(move |_request: AgentRequest| {
        let (n, p) = (n.clone(), p.clone());
        async move {
            let inflight = n.fetch_add(1, Ordering::SeqCst) + 1;
            p.fetch_max(inflight, Ordering::SeqCst);
            for _ in 0..50 {
                tokio::task::yield_now().await;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
            n.fetch_sub(1, Ordering::SeqCst);
            AgentResponse {
                status: 204,
                headers: Vec::new(),
                body: Default::default(),
            }
        }
    })
    .await;
    let mut tasks = Vec::new();
    for _ in 0..24 {
        let client = client.clone();
        tasks.push(tokio::spawn(async move {
            client
                .request("GET", "/agent/v1/home", &[], Vec::new().into())
                .await
                .unwrap()
                .status
        }));
    }
    for task in tasks {
        assert_eq!(task.await.unwrap(), 204);
    }
    let peak = peak.load(Ordering::SeqCst);
    assert!((2..=8).contains(&peak), "peak {peak}");
}

#[tokio::test]
async fn a_closed_client_fails_requests_and_reports_closed() {
    let client = direct(echo).await;
    assert!(!client.is_closed());
    client.close();
    assert!(client.is_closed());
    let err = client
        .request("GET", "/agent/v1/home", &[], Vec::new().into())
        .await
        .unwrap_err();
    assert!(matches!(err, AgentError::Closed), "{err:?}");
}

#[tokio::test]
async fn the_registry_replaces_older_channels_and_forgets_closed_ones() {
    let channels: AgentChannels<String> = AgentChannels::new();
    let first = direct(echo).await;
    let second = direct(echo).await;
    assert!(channels.insert("p1".into(), first.clone()).is_none());
    assert!(channels.insert("p1".into(), second.clone()).is_some());
    assert!(first.is_closed(), "the older channel is dropped");
    assert!(!second.is_closed());
    assert_eq!(channels.keys(), vec!["p1".to_owned()]);
    assert!(channels.get(&"p1".to_owned()).is_some());
    second.close();
    assert!(
        channels.get(&"p1".to_owned()).is_none(),
        "a closed channel is removed"
    );
    assert!(channels.keys().is_empty());
    let third = direct(echo).await;
    channels.insert("p2".into(), third.clone());
    assert!(channels.remove(&"p2".to_owned()).is_some());
    assert!(third.is_closed());
}

// ------------------------------------------------- a real loopback link

async fn listener() -> (TcpListener, SocketAddr) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a = l.local_addr().unwrap();
    (l, a)
}

#[tokio::test]
async fn over_a_real_link_wrapts_request_reaches_the_runners_handler_and_a_second_stream_replaces_the_first()
 {
    let (runner_key, wrapt_key) = (seed(1), seed(2));
    let (l, addr) = listener().await;
    let (p, channels) = policy(true);
    let (b2, a_pub) = (seed(2), runner_key.public_key());
    let hub_policy = p.clone();
    let wrapt = tokio::spawn(async move {
        let (tcp, _) = l.accept().await.unwrap();
        let (tls, peer) = accept_tls(tcp, server_config_pinned(&b2, a_pub).unwrap())
            .await
            .unwrap();
        wrapt_start(
            tls,
            peer,
            SUPPORTED_VERSIONS,
            |_p, _k| async { PairingCheck::Confirmed },
            hub_policy,
        )
        .await
        .unwrap()
    });
    let tls = dial_tls(
        addr,
        client_config(&runner_key, wrapt_key.public_key()).unwrap(),
        HANDSHAKE_TIMEOUT,
    )
    .await
    .unwrap();
    let (runner, version, _) = runner_start(tls, &preface(SUPPORTED_VERSIONS))
        .await
        .unwrap();
    assert_eq!(version, 3);
    let link = wrapt.await.unwrap();

    let calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = calls.clone();
    let handler = Arc::new(move |request: AgentRequest| {
        let seen = seen.clone();
        async move {
            seen.lock().unwrap().push(request.path.clone());
            echo(request).await
        }
    });
    let stream = runner.open(StreamKind::Agent).await.unwrap();
    tokio::spawn(serve_agent(stream, handler.clone()));
    let key = "pairing-1".to_owned();
    let first = channels.get(&key).expect("the first channel is registered");
    let answer = first
        .request(
            "POST",
            "/agent/v1/home/installs",
            &[],
            b"hello".to_vec().into(),
        )
        .await
        .unwrap();
    assert_eq!(&answer.body[..], b"POST /agent/v1/home/installs hello");
    assert_eq!(
        calls.lock().unwrap().as_slice(),
        ["/agent/v1/home/installs"]
    );

    // The runner opens `/agent` again: the new channel replaces the first.
    let stream = runner.open(StreamKind::Agent).await.unwrap();
    tokio::spawn(serve_agent(stream, handler));
    let second = channels
        .get(&key)
        .expect("the second channel is registered");
    assert!(first.is_closed());
    assert!(!second.is_closed());
    let answer = second
        .request("GET", "/agent/v1/home", &[], Vec::new().into())
        .await
        .unwrap();
    assert_eq!(&answer.body[..], b"GET /agent/v1/home ");

    // A closed link closes the channel.
    link.close();
    tokio::time::timeout(Duration::from_secs(10), second.closed())
        .await
        .expect("the channel closes with the link");
    assert!(channels.get(&key).is_none());
}

// ------------------------------------------------------------ wire types

#[test]
fn routes_and_the_move_header_allow_list() {
    assert_eq!(ROUTE_HOME, "/agent/v1/home");
    assert_eq!(ROUTE_HOME_INSTALLS, "/agent/v1/home/installs");
    assert_eq!(ROUTE_HOME_REMOVALS, "/agent/v1/home/removals");
    assert_eq!(MOVE_PREFIX, "/agent/v1/move/");
    let path = install_status_path("0194a1b2-0000-7000-8000-000000000001");
    assert_eq!(
        path,
        "/agent/v1/home/installs/0194a1b2-0000-7000-8000-000000000001"
    );
    assert_eq!(
        parse_install_status_path(&path),
        Some("0194a1b2-0000-7000-8000-000000000001")
    );
    assert_eq!(parse_install_status_path(ROUTE_HOME_INSTALLS), None);
    assert_eq!(
        parse_install_status_path("/agent/v1/home/installs/a/b"),
        None
    );
    assert_eq!(parse_install_status_path("/agent/v1/home/installs/"), None);

    let kept = move_forward_headers(&[
        ("Content-Type".into(), "application/octet-stream".into()),
        ("content-length".into(), "5".into()),
        ("X-Wrapt-Move-Mac".into(), "m".into()),
        ("x-wrapt-move-seq".into(), "3".into()),
        ("x-wrapt-move-nonce".into(), "n".into()),
        ("x-wrapt-move-receive".into(), "r".into()),
        ("x-wrapt-move-answer-mac".into(), "a".into()),
        ("host".into(), "evil.example".into()),
        ("authorization".into(), "Bearer x".into()),
        ("cookie".into(), "a=b".into()),
        ("x-forwarded-for".into(), "1.2.3.4".into()),
    ]);
    let names: Vec<_> = kept.iter().map(|(n, _)| n.to_ascii_lowercase()).collect();
    assert_eq!(names.len(), 7, "{names:?}");
    for bad in ["host", "authorization", "cookie", "x-forwarded-for"] {
        assert!(!names.iter().any(|n| n == bad), "{bad}");
    }
}

#[test]
fn the_capability_wire_shapes_are_exact() {
    let yes = HomeCapability::Available {
        fingerprint: "SHA256:abc".into(),
        os: "ubuntu-24.04".into(),
        kind: "docker".into(),
    };
    let json =
        r#"{"available":true,"fingerprint":"SHA256:abc","os":"ubuntu-24.04","kind":"docker"}"#;
    assert_eq!(serde_json::to_string(&yes).unwrap(), json);
    assert_eq!(serde_json::from_str::<HomeCapability>(json).unwrap(), yes);
    let no = HomeCapability::Unavailable {
        reason: HomeReason::PortsBusy,
    };
    let json = r#"{"available":false,"reason":"ports_busy"}"#;
    assert_eq!(serde_json::to_string(&no).unwrap(), json);
    assert_eq!(serde_json::from_str::<HomeCapability>(json).unwrap(), no);
    assert!(serde_json::from_str::<HomeCapability>(r#"{"available":false}"#).is_err());
    assert!(serde_json::from_str::<HomeCapability>(r#"{"available":true}"#).is_err());
}

#[test]
fn reason_codes_and_states_are_stable_snake_case() {
    let codes = [
        (HomeReason::Kind, "kind"),
        (HomeReason::NotOffered, "not_offered"),
        (HomeReason::NotLinux, "not_linux"),
        (HomeReason::NoHelper, "no_helper"),
        (HomeReason::ImageStore, "image_store"),
        (HomeReason::ComposeMissing, "compose_missing"),
        (HomeReason::PortsBusy, "ports_busy"),
        (HomeReason::AlreadyInstalled, "already_installed"),
        (HomeReason::GrantSignature, "grant_signature"),
        (HomeReason::GrantPairing, "grant_pairing"),
        (HomeReason::GrantFingerprint, "grant_fingerprint"),
        (HomeReason::GrantExpired, "grant_expired"),
        (HomeReason::GrantUsed, "grant_used"),
        (HomeReason::GrantInvalid, "grant_invalid"),
        (HomeReason::ImageNotAllowed, "image_not_allowed"),
        (HomeReason::ImageWithoutCli, "image_without_cli"),
        (HomeReason::PullFailed, "pull_failed"),
        (HomeReason::StartFailed, "start_failed"),
        (HomeReason::PortFailed, "port_failed"),
        (HomeReason::NotReady, "not_ready"),
        (HomeReason::Interrupted, "interrupted"),
        (HomeReason::RemoveRefused, "remove_refused"),
    ];
    for (reason, code) in codes {
        assert_eq!(reason.as_str(), code);
        assert_eq!(
            serde_json::to_string(&reason).unwrap(),
            format!("\"{code}\"")
        );
        assert_eq!(
            serde_json::from_str::<HomeReason>(&format!("\"{code}\"")).unwrap(),
            reason
        );
    }
    let states = [
        (InstallState::Queued, "queued"),
        (InstallState::Checking, "checking"),
        (InstallState::Pulling, "pulling"),
        (InstallState::Starting, "starting"),
        (InstallState::OpeningPort, "opening_port"),
        (InstallState::Ready, "ready"),
        (InstallState::Failed, "failed"),
    ];
    for (state, code) in states {
        assert_eq!(
            serde_json::to_string(&state).unwrap(),
            format!("\"{code}\"")
        );
    }
    let status = InstallStatus {
        grant: "g".into(),
        state: InstallState::Failed,
        reason: Some(HomeReason::PullFailed),
        message: Some("the image could not be pulled".into()),
    };
    let json = r#"{"grant":"g","state":"failed","reason":"pull_failed","message":"the image could not be pulled"}"#;
    assert_eq!(serde_json::to_string(&status).unwrap(), json);
    let ready = InstallStatus {
        grant: "g".into(),
        state: InstallState::Ready,
        reason: None,
        message: None,
    };
    assert_eq!(
        serde_json::to_string(&ready).unwrap(),
        r#"{"grant":"g","state":"ready"}"#
    );
}

#[test]
fn the_spool_request_holds_the_signed_grant_and_is_capped_at_16_kib() {
    let (machine, wrapt) = (seed(2), seed(1));
    let signed = sign_grant(&wrapt, &install_grant(&machine, NOW));
    let spool = SpoolRequest {
        signed: signed.clone(),
    };
    let bytes = spool.to_bytes().unwrap();
    assert!(bytes.len() <= SPOOL_MAX);
    assert_eq!(SPOOL_MAX, 16 * 1024);
    assert_eq!(SpoolRequest::from_bytes(&bytes).unwrap().signed, signed);
    assert!(SpoolRequest::from_bytes(&vec![b' '; SPOOL_MAX + 1]).is_err());
    assert!(SpoolRequest::from_bytes(b"{}").is_err());
    let huge = SpoolRequest {
        signed: SignedGrant {
            grant: "x".repeat(SPOOL_MAX),
            signature: signed.signature,
        },
    };
    assert!(huge.to_bytes().is_err());
}

// ------------------------------------------------------------ the grant

const NOW: i64 = 1_800_000_000;
const SERVER_REPO: &str = "ghcr.io/example/wrapt";
const WEB_REPO: &str = "ghcr.io/example/wrapt-web";

fn digest(c: char) -> String {
    format!("sha256:{}", c.to_string().repeat(64))
}

fn install_grant(machine: &LinkKey, now: i64) -> HomeGrant {
    HomeGrant {
        op: GrantOp::Install,
        grant: "0194a1b2-0000-7000-8000-000000000001".into(),
        pairing: "pairing-1".into(),
        fingerprint: machine.public_key().fingerprint(),
        server: "server-1".into(),
        issued_at: now,
        expires_at: now + 600,
        server_image: Some(format!("{SERVER_REPO}@{}", digest('a'))),
        web_image: Some(format!("{WEB_REPO}@{}", digest('b'))),
        tag: Some("v1.2.3".into()),
        domain: Some("wrapt.home.example".into()),
        files_domain: Some("files.home.example".into()),
        home_network: Some(false),
        setup_token_sha256: Some("c".repeat(64)),
        install: None,
    }
}

fn remove_grant(machine: &LinkKey, now: i64) -> HomeGrant {
    HomeGrant {
        op: GrantOp::Remove,
        grant: "0194a1b2-0000-7000-8000-000000000002".into(),
        pairing: "pairing-1".into(),
        fingerprint: machine.public_key().fingerprint(),
        server: "server-1".into(),
        issued_at: now,
        expires_at: now + 600,
        server_image: None,
        web_image: None,
        tag: None,
        domain: None,
        files_domain: None,
        home_network: None,
        setup_token_sha256: None,
        install: Some("0194a1b2-0000-7000-8000-000000000001".into()),
    }
}

struct Rig {
    wrapt: LinkKey,
    machine: LinkKey,
}

impl Rig {
    fn new() -> Self {
        Self {
            wrapt: seed(1),
            machine: seed(2),
        }
    }

    fn check(&self, signed: &SignedGrant, now: i64) -> Result<HomeGrant, HomeReason> {
        self.check_with(signed, now, |_| false)
    }

    fn check_with(
        &self,
        signed: &SignedGrant,
        now: i64,
        spent: impl Fn(&str) -> bool,
    ) -> Result<HomeGrant, HomeReason> {
        let wrapt_key = self.wrapt.public_key();
        let fingerprint = self.machine.public_key().fingerprint();
        verify_grant(
            signed,
            &GrantContext {
                wrapt_key: &wrapt_key,
                pairing: "pairing-1",
                fingerprint: &fingerprint,
                now,
                server_repository: SERVER_REPO,
                web_repository: WEB_REPO,
            },
            spent,
        )
    }

    fn sign(&self, grant: &HomeGrant) -> SignedGrant {
        sign_grant(&self.wrapt, grant)
    }

    /// The reason a changed install grant is refused with, signed correctly.
    fn refused(&self, change: impl FnOnce(&mut HomeGrant)) -> HomeReason {
        let mut grant = install_grant(&self.machine, NOW);
        change(&mut grant);
        self.check(&self.sign(&grant), NOW).unwrap_err()
    }
}

#[test]
fn a_signed_grant_verifies_and_comes_back_as_signed() {
    let rig = Rig::new();
    let grant = install_grant(&rig.machine, NOW);
    let signed = rig.sign(&grant);
    assert_eq!(rig.check(&signed, NOW).unwrap(), grant);
    // The signed text is JSON of exactly the D2 fields.
    let value: serde_json::Value = serde_json::from_str(&signed.grant).unwrap();
    let mut keys: Vec<_> = value.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "domain",
            "expires_at",
            "files_domain",
            "fingerprint",
            "grant",
            "home_network",
            "issued_at",
            "op",
            "pairing",
            "server",
            "server_image",
            "setup_token_sha256",
            "tag",
            "web_image"
        ]
    );
    assert_eq!(value["op"], "install");
    // The wire form of the signed grant round trips.
    let wire = serde_json::to_string(&signed).unwrap();
    assert_eq!(serde_json::from_str::<SignedGrant>(&wire).unwrap(), signed);
    // A remove grant names the install and no install fields.
    let remove = rig.sign(&remove_grant(&rig.machine, NOW));
    let value: serde_json::Value = serde_json::from_str(&remove.grant).unwrap();
    assert_eq!(value["op"], "remove");
    assert!(value.get("domain").is_none());
    assert_eq!(rig.check(&remove, NOW).unwrap().op, GrantOp::Remove);
}

#[test]
fn the_signature_covers_the_label_and_every_byte() {
    let rig = Rig::new();
    let signed = rig.sign(&install_grant(&rig.machine, NOW));
    // A changed byte of the grant text.
    let mut changed = signed.clone();
    changed.grant = changed
        .grant
        .replace("wrapt.home.example", "wrapt.home.exampl3");
    assert_eq!(
        rig.check(&changed, NOW).unwrap_err(),
        HomeReason::GrantSignature
    );
    // A changed signature.
    let mut bad = signed.clone();
    bad.signature = "A".repeat(bad.signature.len());
    assert_eq!(
        rig.check(&bad, NOW).unwrap_err(),
        HomeReason::GrantSignature
    );
    for junk in ["", "!!!not base64!!!", "AAAA"] {
        let mut bad = signed.clone();
        bad.signature = junk.into();
        assert_eq!(
            rig.check(&bad, NOW).unwrap_err(),
            HomeReason::GrantSignature,
            "{junk:?}"
        );
    }
    // Another key signed it.
    let other = sign_grant(&seed(9), &install_grant(&rig.machine, NOW));
    assert_eq!(
        rig.check(&other, NOW).unwrap_err(),
        HomeReason::GrantSignature
    );
    // The right key over another label (or none) does not verify.
    use base64::Engine as _;
    for label in ["wrapt-home-grant.v2\n", "", "wrapt-link\n"] {
        let message = [label.as_bytes(), signed.grant.as_bytes()].concat();
        let relabeled = SignedGrant {
            grant: signed.grant.clone(),
            signature: base64::engine::general_purpose::STANDARD.encode(rig.wrapt.sign(&message)),
        };
        assert_eq!(
            rig.check(&relabeled, NOW).unwrap_err(),
            HomeReason::GrantSignature,
            "{label:?}"
        );
    }
    // The right label does verify (the signature is standard base64).
    let message = [b"wrapt-home-grant.v1\n".as_slice(), signed.grant.as_bytes()].concat();
    let again = SignedGrant {
        grant: signed.grant.clone(),
        signature: base64::engine::general_purpose::STANDARD.encode(rig.wrapt.sign(&message)),
    };
    assert!(rig.check(&again, NOW).is_ok());
}

#[test]
fn a_correctly_signed_grant_that_is_not_the_grant_shape_is_invalid() {
    let rig = Rig::new();
    for text in [
        "not json".to_owned(),
        "{}".to_owned(),
        r#"{"op":"install"}"#.to_owned(),
        {
            let mut v: serde_json::Value =
                serde_json::from_str(&rig.sign(&install_grant(&rig.machine, NOW)).grant).unwrap();
            v["extra"] = "x".into();
            v.to_string()
        },
        {
            let mut v: serde_json::Value =
                serde_json::from_str(&rig.sign(&install_grant(&rig.machine, NOW)).grant).unwrap();
            v["op"] = "format".into();
            v.to_string()
        },
    ] {
        let message = [b"wrapt-home-grant.v1\n".as_slice(), text.as_bytes()].concat();
        use base64::Engine as _;
        let signed = SignedGrant {
            grant: text.clone(),
            signature: base64::engine::general_purpose::STANDARD.encode(rig.wrapt.sign(&message)),
        };
        assert_eq!(
            rig.check(&signed, NOW).unwrap_err(),
            HomeReason::GrantInvalid,
            "{text}"
        );
    }
}

#[test]
fn the_pairing_and_the_machines_fingerprint_must_match() {
    let rig = Rig::new();
    assert_eq!(
        rig.refused(|g| g.pairing = "pairing-2".into()),
        HomeReason::GrantPairing
    );
    assert_eq!(
        rig.refused(|g| g.fingerprint = seed(7).public_key().fingerprint()),
        HomeReason::GrantFingerprint
    );
}

#[test]
fn the_time_window_has_exact_edges_and_a_ten_minute_lifetime() {
    let rig = Rig::new();
    let signed = rig.sign(&install_grant(&rig.machine, NOW));
    let (issued, expires) = (NOW, NOW + 600);
    for ok in [issued - 300, issued, expires, expires + 300] {
        assert!(rig.check(&signed, ok).is_ok(), "{ok}");
    }
    for bad in [issued - 301, expires + 301, 0, i64::MAX] {
        assert_eq!(
            rig.check(&signed, bad).unwrap_err(),
            HomeReason::GrantExpired,
            "{bad}"
        );
    }
    // A lifetime over 10 minutes is refused however it is placed.
    assert_eq!(
        rig.refused(|g| g.expires_at = g.issued_at + 601),
        HomeReason::GrantExpired
    );
    assert_eq!(
        rig.refused(|g| g.expires_at = g.issued_at - 1),
        HomeReason::GrantExpired
    );
    let mut long = install_grant(&rig.machine, NOW);
    long.expires_at = long.issued_at + 600;
    assert!(rig.check(&rig.sign(&long), NOW).is_ok());
}

#[test]
fn a_spent_grant_is_refused_by_the_callers_check() {
    let rig = Rig::new();
    let signed = rig.sign(&install_grant(&rig.machine, NOW));
    let spent = |id: &str| id == "0194a1b2-0000-7000-8000-000000000001";
    assert_eq!(
        rig.check_with(&signed, NOW, spent).unwrap_err(),
        HomeReason::GrantUsed
    );
    assert!(rig.check_with(&signed, NOW, |_| false).is_ok());
}

#[test]
fn domains_follow_the_grammar() {
    let rig = Rig::new();
    for good in [
        "wrapt.example",
        "a",
        "a-b.c-d.example",
        "x1.y2.z3",
        &format!("{}.example", "a".repeat(63)),
    ] {
        assert!(
            rig.check(
                &rig.sign(&grant_with(&rig, |g| g.domain = Some(good.into()))),
                NOW
            )
            .is_ok(),
            "{good}"
        );
    }
    let too_long = format!(
        "{}.{}.{}.{}",
        "a".repeat(63),
        "b".repeat(63),
        "c".repeat(63),
        "d".repeat(62)
    );
    assert_eq!(too_long.len(), 254);
    let at_limit = format!(
        "{}.{}.{}.{}",
        "a".repeat(63),
        "b".repeat(63),
        "c".repeat(63),
        "d".repeat(61)
    );
    assert_eq!(at_limit.len(), 253);
    assert!(
        rig.check(
            &rig.sign(&grant_with(&rig, |g| g.domain = Some(at_limit.clone()))),
            NOW
        )
        .is_ok()
    );
    for bad in [
        "a;b.example",
        "a$b.example",
        "$(x).example",
        "a b.example",
        "-a.example",
        "a.-b.example",
        "a..b",
        ".a.example",
        "a.example.",
        "A.example",
        "wrapt.example\n",
        "a_b.example",
        "wrapt.example;rm -rf /",
        "",
        "a.b-",
        "ünicode.example",
        &"a".repeat(64),
        &too_long,
        "1.2.3.4",
        "999.1.1.1",
        "a/b.example",
        "a:443.example",
        "`id`.example",
    ] {
        assert_eq!(
            rig.refused(|g| g.domain = Some(bad.into())),
            HomeReason::GrantInvalid,
            "{bad:?}"
        );
    }
    // The files domain follows the same grammar and may be absent.
    assert_eq!(
        rig.refused(|g| g.files_domain = Some("a b".into())),
        HomeReason::GrantInvalid
    );
    assert!(
        rig.check(&rig.sign(&grant_with(&rig, |g| g.files_domain = None)), NOW)
            .is_ok()
    );
}

fn grant_with(rig: &Rig, change: impl FnOnce(&mut HomeGrant)) -> HomeGrant {
    let mut grant = install_grant(&rig.machine, NOW);
    change(&mut grant);
    grant
}

#[test]
fn an_ipv4_literal_is_a_domain_only_on_a_home_network() {
    let rig = Rig::new();
    let home = |g: &mut HomeGrant| {
        g.domain = Some("192.168.1.20".into());
        g.files_domain = None;
        g.home_network = Some(true);
    };
    assert!(rig.check(&rig.sign(&grant_with(&rig, home)), NOW).is_ok());
    assert_eq!(
        rig.refused(|g| {
            g.domain = Some("192.168.1.20".into());
            g.home_network = Some(false);
        }),
        HomeReason::GrantInvalid
    );
    for bad in [
        "192.168.1",
        "300.1.1.1",
        "1.2.3.4.5",
        "1.2.3.-4",
        "01.2.3.4",
    ] {
        let mut g = grant_with(&rig, home);
        g.domain = Some(bad.into());
        // A malformed literal is still a valid name only when it parses as labels; the
        // all-numeric ones with the wrong shape or range are not an address.
        let verdict = rig.check(&rig.sign(&g), NOW);
        if bad == "192.168.1" || bad == "1.2.3.4.5" {
            // All-digit labels are ordinary names.
            assert!(verdict.is_ok(), "{bad}");
        } else {
            assert_eq!(verdict.unwrap_err(), HomeReason::GrantInvalid, "{bad}");
        }
    }
}

#[test]
fn tags_digests_fingerprints_and_setup_hashes_follow_their_grammar() {
    let rig = Rig::new();
    for good in ["v1", "1.2.3", "a_b-c.D", &"x".repeat(64)] {
        assert!(
            rig.check(
                &rig.sign(&grant_with(&rig, |g| g.tag = Some(good.into()))),
                NOW
            )
            .is_ok(),
            "{good}"
        );
    }
    for bad in [
        "",
        "a b",
        "a/b",
        "a:b",
        "a;b",
        "$x",
        "$(x)",
        &"x".repeat(65),
        "é",
    ] {
        assert_eq!(
            rig.refused(|g| g.tag = Some(bad.into())),
            HomeReason::GrantInvalid,
            "{bad:?}"
        );
    }
    let image = |d: &str| format!("{SERVER_REPO}@{d}");
    for bad in [
        digest('a')[..70].to_owned(), // 63 hex
        format!("{}a", digest('a')),  // 65 hex
        format!("sha256:{}", "A".repeat(64)),
        format!("sha256:{}", "g".repeat(64)),
        format!("sha512:{}", "a".repeat(64)),
        String::new(),
    ] {
        assert_eq!(
            rig.refused(|g| g.server_image = Some(image(&bad))),
            HomeReason::GrantInvalid,
            "{bad}"
        );
    }
    for bad in [
        SERVER_REPO.to_owned(),                             // no digest
        format!("{SERVER_REPO}:v1"),                        // a tag, not a digest
        format!("@{}", digest('a')),                        // no repository
        format!("ghcr.io/Example/wrapt@{}", digest('a')),   // upper case
        format!("ghcr.io/ex ample/wrapt@{}", digest('a')),  // space
        format!("ghcr.io//wrapt@{}", digest('a')),          // empty component
        format!("ghcr.io/example/-wrapt@{}", digest('a')),  // leading separator
        format!("ghcr.io/example/wrapt;x@{}", digest('a')), // metacharacter
        format!("ghcr.io/example/$(x)@{}", digest('a')),
    ] {
        assert_eq!(
            rig.refused(|g| g.server_image = Some(bad.clone())),
            HomeReason::GrantInvalid,
            "{bad}"
        );
    }
    assert_eq!(
        rig.refused(|g| g.web_image = Some(format!("{WEB_REPO}@sha256:{}", "b".repeat(63)))),
        HomeReason::GrantInvalid
    );
    for bad in [
        "c".repeat(63),
        "c".repeat(65),
        "C".repeat(64),
        format!("{}g", "c".repeat(63)),
        String::new(),
    ] {
        assert_eq!(
            rig.refused(|g| g.setup_token_sha256 = Some(bad.clone())),
            HomeReason::GrantInvalid,
            "{bad}"
        );
    }
    for bad in [
        "SHA256:".to_owned(),
        "MD5:abc".to_owned(),
        format!("SHA256:{}=", "a".repeat(43)),
        format!("SHA256:{}", "a".repeat(42)),
        format!("SHA256:{}", "a".repeat(44)),
        format!("sha256:{}", "a".repeat(43)),
        format!("SHA256:{};x", "a".repeat(41)),
    ] {
        // Same fingerprint grammar failing is only reached after the machine's check, so a
        // wrong-shape fingerprint reports `grant_fingerprint` (it cannot equal the machine's).
        assert_eq!(
            rig.refused(|g| g.fingerprint = bad.clone()),
            HomeReason::GrantFingerprint,
            "{bad}"
        );
    }
    // Missing and extra fields.
    assert_eq!(rig.refused(|g| g.tag = None), HomeReason::GrantInvalid);
    assert_eq!(rig.refused(|g| g.domain = None), HomeReason::GrantInvalid);
    assert_eq!(
        rig.refused(|g| g.home_network = None),
        HomeReason::GrantInvalid
    );
    assert_eq!(
        rig.refused(|g| g.server_image = None),
        HomeReason::GrantInvalid
    );
    assert_eq!(
        rig.refused(|g| g.install = Some("0194a1b2-0000-7000-8000-000000000001".into())),
        HomeReason::GrantInvalid
    );
    assert_eq!(
        rig.refused(|g| g.grant = "not a uuid".into()),
        HomeReason::GrantInvalid
    );
    assert_eq!(
        rig.refused(|g| g.server = String::new()),
        HomeReason::GrantInvalid
    );
}

#[test]
fn image_repositories_must_equal_the_allowed_ones() {
    let rig = Rig::new();
    assert_eq!(
        rig.refused(|g| g.server_image = Some(format!("ghcr.io/example/other@{}", digest('a')))),
        HomeReason::ImageNotAllowed
    );
    assert_eq!(
        rig.refused(|g| g.web_image = Some(format!("{SERVER_REPO}@{}", digest('b')))),
        HomeReason::ImageNotAllowed
    );
    assert_eq!(
        rig.refused(|g| g.server_image = Some(format!("docker.io/library/alpine@{}", digest('a')))),
        HomeReason::ImageNotAllowed
    );
    // A host with a port is a valid repository grammar; it is still not the allowed one.
    assert_eq!(
        rig.refused(|g| g.web_image = Some(format!(
            "registry.example:5000/example/wrapt-web@{}",
            digest('b')
        ))),
        HomeReason::ImageNotAllowed
    );
}

#[test]
fn remove_grants_need_an_install_and_carry_no_install_fields() {
    let rig = Rig::new();
    let ok = remove_grant(&rig.machine, NOW);
    assert!(rig.check(&rig.sign(&ok), NOW).is_ok());
    let mut none = ok.clone();
    none.install = None;
    assert_eq!(
        rig.check(&rig.sign(&none), NOW).unwrap_err(),
        HomeReason::GrantInvalid
    );
    let mut bad = ok.clone();
    bad.install = Some("not a uuid".into());
    assert_eq!(
        rig.check(&rig.sign(&bad), NOW).unwrap_err(),
        HomeReason::GrantInvalid
    );
    let mut extra = ok.clone();
    extra.domain = Some("wrapt.example".into());
    assert_eq!(
        rig.check(&rig.sign(&extra), NOW).unwrap_err(),
        HomeReason::GrantInvalid
    );
    // A remove grant is not bound to image repositories.
    assert!(rig.check(&rig.sign(&ok), NOW).is_ok());
}

#[test]
fn refusals_come_in_the_documented_order() {
    let rig = Rig::new();
    // Signature before everything: a bad signature on an otherwise wrong grant.
    let mut wrong = install_grant(&rig.machine, NOW);
    wrong.pairing = "other".into();
    let mut signed = rig.sign(&wrong);
    signed.signature = "AAAA".into();
    assert_eq!(
        rig.check(&signed, NOW).unwrap_err(),
        HomeReason::GrantSignature
    );
    // Pairing before fingerprint.
    let mut g = install_grant(&rig.machine, NOW);
    g.pairing = "other".into();
    g.fingerprint = seed(7).public_key().fingerprint();
    assert_eq!(
        rig.check(&rig.sign(&g), NOW).unwrap_err(),
        HomeReason::GrantPairing
    );
    // Fingerprint before the window.
    let mut g = install_grant(&rig.machine, NOW);
    g.fingerprint = seed(7).public_key().fingerprint();
    assert_eq!(
        rig.check(&rig.sign(&g), NOW + 100_000).unwrap_err(),
        HomeReason::GrantFingerprint
    );
    // The window before spent.
    let g = install_grant(&rig.machine, NOW);
    assert_eq!(
        rig.check_with(&rig.sign(&g), NOW + 100_000, |_| true)
            .unwrap_err(),
        HomeReason::GrantExpired
    );
    // Spent before the grammar.
    let mut g = install_grant(&rig.machine, NOW);
    g.domain = Some("bad domain".into());
    assert_eq!(
        rig.check_with(&rig.sign(&g), NOW, |_| true).unwrap_err(),
        HomeReason::GrantUsed
    );
    // The grammar before the image allow-list.
    let mut g = install_grant(&rig.machine, NOW);
    g.domain = Some("bad domain".into());
    g.server_image = Some(format!("ghcr.io/example/other@{}", digest('a')));
    assert_eq!(
        rig.check(&rig.sign(&g), NOW).unwrap_err(),
        HomeReason::GrantInvalid
    );
}

#[test]
fn a_grant_that_is_not_an_object_of_this_shape_never_panics() {
    let rig = Rig::new();
    for text in ["null", "[]", "\"x\"", "1", "{\"op\":1}"] {
        let message = [b"wrapt-home-grant.v1\n".as_slice(), text.as_bytes()].concat();
        use base64::Engine as _;
        let signed = SignedGrant {
            grant: text.into(),
            signature: base64::engine::general_purpose::STANDARD.encode(rig.wrapt.sign(&message)),
        };
        assert_eq!(
            rig.check(&signed, NOW).unwrap_err(),
            HomeReason::GrantInvalid,
            "{text}"
        );
    }
    let _ = LinkError::Closed; // keep the import used on every cfg
}

// ------------------------------------------------- D7: the loopback dial

#[cfg(feature = "client")]
mod loopback_dial {
    use super::*;
    use http_body_util::Empty;
    use hyper::{Request, Response, body::Bytes, service::service_fn};
    use hyper_util::rt::TokioIo;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use wrapt_runner_link::{UpgradeTls, upgrade_dial_via};

    const HOST: &str = "wrapt-home.example";

    /// A TLS upgrade server whose outer certificate is self-signed for [`HOST`]. It records the
    /// SNI name and the `Host` header it saw and echoes the upgraded bytes once.
    async fn stand_in() -> (SocketAddr, Arc<Mutex<Vec<(Option<String>, String)>>>) {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let cert = rcgen::generate_simple_self_signed(vec![HOST.to_owned()]).unwrap();
        let der = cert.cert.der().clone();
        let key = rustls::pki_types::PrivateKeyDer::Pkcs8(
            rustls::pki_types::PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()),
        );
        let config = Arc::new(
            rustls::ServerConfig::builder()
                .with_no_client_auth()
                .with_single_cert(vec![der], key)
                .unwrap(),
        );
        let (l, addr) = listener().await;
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = seen.clone();
        tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = l.accept().await else {
                    return;
                };
                let acceptor = tokio_rustls::TlsAcceptor::from(config.clone());
                let record = record.clone();
                tokio::spawn(async move {
                    let Ok(tls) = acceptor.accept(tcp).await else {
                        return;
                    };
                    let sni = tls.get_ref().1.server_name().map(str::to_owned);
                    let svc = service_fn(move |mut req: Request<hyper::body::Incoming>| {
                        let record = record.clone();
                        let sni = sni.clone();
                        async move {
                            let host = req
                                .headers()
                                .get("host")
                                .and_then(|h| h.to_str().ok())
                                .unwrap_or_default()
                                .to_owned();
                            record.lock().unwrap().push((sni, host));
                            let on = hyper::upgrade::on(&mut req);
                            tokio::spawn(async move {
                                if let Ok(up) = on.await {
                                    let mut io = TokioIo::new(up);
                                    let mut buf = [0u8; 4];
                                    if io.read_exact(&mut buf).await.is_ok() {
                                        let _ = io.write_all(&buf).await;
                                        let _ = io.flush().await;
                                    }
                                }
                            });
                            Ok::<_, std::convert::Infallible>(
                                Response::builder()
                                    .status(101)
                                    .header("connection", "upgrade")
                                    .header("upgrade", "wrapt-link")
                                    .body(Empty::<Bytes>::new())
                                    .unwrap(),
                            )
                        }
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(tls), svc)
                        .with_upgrades()
                        .await;
                });
            }
        });
        (addr, seen)
    }

    #[tokio::test]
    async fn the_connect_address_is_overridden_while_the_name_and_host_come_from_the_url() {
        let (addr, seen) = stand_in().await;
        let url = format!("https://{HOST}:{}", addr.port());
        // The name does not resolve; only the override can reach the stand-in.
        let mut up = upgrade_dial_via(&url, UpgradeTls::AnyCertificate, Some(addr))
            .await
            .unwrap();
        up.write_all(b"ping").await.unwrap();
        up.flush().await.unwrap();
        let mut back = [0u8; 4];
        up.read_exact(&mut back).await.unwrap();
        assert_eq!(&back, b"ping");
        let seen = seen.lock().unwrap().clone();
        assert_eq!(
            seen,
            [(Some(HOST.to_owned()), format!("{HOST}:{}", addr.port()))]
        );
    }

    #[tokio::test]
    async fn a_self_signed_outer_certificate_still_needs_the_any_certificate_mode() {
        let (addr, _) = stand_in().await;
        let url = format!("https://{HOST}:{}", addr.port());
        let err = upgrade_dial_via(&url, UpgradeTls::PublicChain, Some(addr))
            .await
            .map(|_| ())
            .unwrap_err();
        assert!(matches!(err, LinkError::Io(_)), "{err:?}");
    }

    #[tokio::test]
    async fn an_override_whose_port_differs_from_the_url_is_refused() {
        let (addr, _) = stand_in().await;
        let other: SocketAddr = ([127, 0, 0, 1], addr.port().wrapping_add(1)).into();
        let err = upgrade_dial_via(
            &format!("https://{HOST}:{}", addr.port()),
            UpgradeTls::AnyCertificate,
            Some(other),
        )
        .await
        .map(|_| ())
        .unwrap_err();
        assert!(matches!(err, LinkError::Protocol(_)), "{err:?}");
    }
}
