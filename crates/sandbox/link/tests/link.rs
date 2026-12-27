#![allow(clippy::unwrap_used, clippy::expect_used)]
//! OV4c T1 and T2: the link crate over loopback TCP and in-memory pipes.
//!
//! Waits are bounded; nothing asserts a duration.

use std::{
    collections::HashSet,
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use rand::{SeedableRng, rngs::StdRng};
use rustls::{
    DigitallySignedStruct, DistinguishedName, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime},
    server::danger::{ClientCertVerified, ClientCertVerifier},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use wrapt_runner_link::moved::{
    MovedDirection, MovedNotice, MovedOutcome, RunnerStarted, runner_start_or_moved,
    wrapt_answer_moved,
};
use wrapt_runner_link::{
    ALPN, AcceptedState, Backoff, BackoffPreset, EndedState, HANDSHAKE_TIMEOUT, LinkError, LinkKey,
    LinkSlots, OpenError, PREFACE_MAX, PairingCheck, PeerKey, PinVerifier, Preface, PrefaceAnswer,
    Refusal, RunnerLink, SUPPORTED_VERSIONS, StreamKind, StreamPolicy, UpdateSide, WraptLink,
    accept_tls, client_config, client_config_with_verifier, dial_tls, negotiate, peer_key_of,
    runner_start, server_config_any_ed25519, server_config_pinned, server_config_with_verifier,
    tls_accept, tls_connect, wrapt_start,
};

fn seed(n: u8) -> LinkKey {
    LinkKey::from_seed([n; 32])
}

async fn listener() -> (TcpListener, SocketAddr) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a = l.local_addr().unwrap();
    (l, a)
}

// ---------------------------------------------------------------- T1: keys

#[test]
fn key_debug_prints_no_secret_and_roundtrips() {
    let key = seed(7);
    let shown = format!("{key:?}");
    let der = key.to_pkcs8_der();
    assert!(!shown.contains(&format!("{:?}", &der[..])));
    assert!(!shown.contains("07, 07"));
    assert!(shown.contains("SHA256:"), "{shown}");
    let again = LinkKey::from_pkcs8_der(&der).unwrap();
    assert_eq!(again.public_key(), key.public_key());
    assert_ne!(LinkKey::generate().public_key(), key.public_key());
    assert!(LinkKey::from_pkcs8_der(b"not der").is_err());
}

#[test]
fn peer_key_openssh_and_fingerprint_match_the_pairing_crate() {
    let key = seed(9);
    let peer = key.public_key();
    let line = peer.to_openssh();
    assert!(line.starts_with("ssh-ed25519 AAAA"), "{line}");
    assert_eq!(PeerKey::from_openssh(&line).unwrap(), peer);
    assert!(PeerKey::from_openssh("ssh-rsa AAAA nope").is_err());
    let theirs = wrapt_runner_pairing::key::MachineKey::from_seed([9; 32]);
    assert_eq!(theirs.public().line(), line);
    assert_eq!(theirs.public().fingerprint(), peer.fingerprint());
    assert!(peer.fingerprint().starts_with("SHA256:"));
}

// ------------------------------------------------------------ T1: TLS

#[tokio::test]
async fn pinned_handshake_succeeds_both_ways() {
    let (a, b) = (seed(1), seed(2));
    let (l, addr) = listener().await;
    let server_cfg = server_config_pinned(&b, a.public_key()).unwrap();
    let server = tokio::spawn(async move {
        let (tcp, _) = l.accept().await.unwrap();
        let (mut s, peer) = accept_tls(tcp, server_cfg).await.unwrap();
        let mut buf = [0u8; 5];
        s.read_exact(&mut buf).await.unwrap();
        s.write_all(&buf).await.unwrap();
        s.flush().await.unwrap();
        peer
    });
    let mut c = dial_tls(
        addr,
        client_config(&a, b.public_key()).unwrap(),
        HANDSHAKE_TIMEOUT,
    )
    .await
    .unwrap();
    assert_eq!(peer_key_of(c.get_ref().1), Some(b.public_key()));
    c.write_all(b"hello").await.unwrap();
    c.flush().await.unwrap();
    let mut back = [0u8; 5];
    c.read_exact(&mut back).await.unwrap();
    assert_eq!(&back, b"hello");
    assert_eq!(server.await.unwrap(), a.public_key());
}

#[tokio::test]
async fn a_server_with_another_key_is_refused_by_the_client() {
    let (a, b, other) = (seed(1), seed(2), seed(3));
    let (l, addr) = listener().await;
    let server_cfg = server_config_pinned(&other, a.public_key()).unwrap();
    let server = tokio::spawn(async move {
        let (tcp, _) = l.accept().await.unwrap();
        accept_tls(tcp, server_cfg).await.map(|_| ())
    });
    let err = dial_tls(
        addr,
        client_config(&a, b.public_key()).unwrap(),
        HANDSHAKE_TIMEOUT,
    )
    .await
    .map(|_| ())
    .unwrap_err();
    assert!(matches!(err, LinkError::KeyRefused), "{err:?}");
    // The server side saw the client abort, and never an accepted link.
    assert!(server.await.unwrap().is_err());
}

#[tokio::test]
async fn a_client_with_another_key_is_refused_by_the_pinned_server() {
    let (a, b, other) = (seed(1), seed(2), seed(3));
    let (l, addr) = listener().await;
    let server_cfg = server_config_pinned(&b, a.public_key()).unwrap();
    let server = tokio::spawn(async move {
        let (tcp, _) = l.accept().await.unwrap();
        accept_tls(tcp, server_cfg).await.map(|_| ())
    });
    // TLS 1.3 lets the client finish first; it learns of the refusal from the alert it reads.
    let mut c = dial_tls(
        addr,
        client_config(&other, b.public_key()).unwrap(),
        HANDSHAKE_TIMEOUT,
    )
    .await
    .unwrap();
    let mut buf = [0u8; 1];
    let read_err = c.read(&mut buf).await.unwrap_err();
    assert!(matches!(
        LinkError::from_io(read_err),
        LinkError::KeyRefused
    ));
    let server_err = server.await.unwrap().unwrap_err();
    assert!(
        matches!(server_err, LinkError::KeyRefused),
        "{server_err:?}"
    );
}

#[tokio::test]
async fn the_acceptor_takes_any_ed25519_key_and_reports_it() {
    let (b, other) = (seed(2), seed(3));
    let (l, addr) = listener().await;
    let server_cfg = server_config_any_ed25519(&b).unwrap();
    let server = tokio::spawn(async move {
        let (tcp, _) = l.accept().await.unwrap();
        let (_s, peer) = accept_tls(tcp, server_cfg).await.unwrap();
        peer
    });
    let _c = dial_tls(
        addr,
        client_config(&other, b.public_key()).unwrap(),
        HANDSHAKE_TIMEOUT,
    )
    .await
    .unwrap();
    assert_eq!(server.await.unwrap(), other.public_key());
}

fn p256_cert() -> (CertificateDer<'static>, rcgen::KeyPair) {
    let kp = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    let cert = rcgen::CertificateParams::new(vec!["p256.example".to_owned()])
        .unwrap()
        .self_signed(&kp)
        .unwrap();
    (cert.der().clone(), kp)
}

fn name() -> ServerName<'static> {
    ServerName::try_from("wrapt-link.invalid").unwrap()
}

#[test]
fn a_p256_certificate_is_refused_by_both_verifiers() {
    let (cert, _) = p256_cert();
    let v = PinVerifier::pinned(seed(2).public_key());
    assert!(
        v.verify_server_cert(&cert, &[], &name(), &[], UnixTime::now())
            .is_err()
    );
    let any = PinVerifier::any_ed25519();
    assert!(any.verify_client_cert(&cert, &[], UnixTime::now()).is_err());
}

#[test]
fn a_chain_of_two_is_refused_even_with_the_right_key() {
    let key = seed(2);
    let (good, _) = key.identity();
    let (extra, _) = seed(5).identity();
    let v = PinVerifier::pinned(key.public_key());
    assert!(
        v.verify_server_cert(&good[0], &[], &name(), &[], UnixTime::now())
            .is_ok()
    );
    assert!(
        v.verify_server_cert(&good[0], &extra, &name(), &[], UnixTime::now())
            .is_err()
    );
    let any = PinVerifier::any_ed25519();
    assert!(
        any.verify_client_cert(&good[0], &extra, UnixTime::now())
            .is_err()
    );
}

#[test]
fn verifiers_offer_only_ed25519() {
    let v = PinVerifier::pinned(seed(2).public_key());
    assert_eq!(
        ServerCertVerifier::supported_verify_schemes(&v),
        vec![SignatureScheme::ED25519]
    );
    assert_eq!(
        ClientCertVerifier::supported_verify_schemes(&v),
        vec![SignatureScheme::ED25519]
    );
}

#[tokio::test]
async fn a_p256_server_fails_the_handshake() {
    let a = seed(1);
    let (l, addr) = listener().await;
    let (cert, kp) = p256_cert();
    let cfg = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS13])
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![cert],
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(kp.serialize_der())),
    )
    .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(cfg));
    tokio::spawn(async move {
        let (tcp, _) = l.accept().await.unwrap();
        let _ = acceptor.accept(tcp).await;
    });
    let r = dial_tls(
        addr,
        client_config(&a, seed(2).public_key()).unwrap(),
        HANDSHAKE_TIMEOUT,
    )
    .await;
    assert!(r.is_err());
}

fn tls12_only_server(key: &LinkKey) -> Arc<rustls::ServerConfig> {
    let (chain, pk) = key.identity();
    let mut cfg = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS12])
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(chain, pk)
    .unwrap();
    cfg.alpn_protocols = vec![ALPN.to_vec()];
    Arc::new(cfg)
}

#[tokio::test]
async fn a_tls12_only_peer_fails() {
    let (a, b) = (seed(1), seed(2));
    let (l, addr) = listener().await;
    let acceptor = tokio_rustls::TlsAcceptor::from(tls12_only_server(&b));
    tokio::spawn(async move {
        let (tcp, _) = l.accept().await.unwrap();
        let _ = acceptor.accept(tcp).await;
    });
    let r = dial_tls(
        addr,
        client_config(&a, b.public_key()).unwrap(),
        HANDSHAKE_TIMEOUT,
    )
    .await;
    assert!(r.is_err());
    assert!(!matches!(r.err(), Some(LinkError::KeyRefused)));
}

#[tokio::test]
async fn a_missing_alpn_fails_on_both_sides() {
    let (a, b) = (seed(1), seed(2));
    // A client that offers no ALPN to our acceptor.
    {
        let (l, addr) = listener().await;
        let server_cfg = server_config_pinned(&b, a.public_key()).unwrap();
        let server = tokio::spawn(async move {
            let (tcp, _) = l.accept().await.unwrap();
            accept_tls(tcp, server_cfg).await.map(|_| ())
        });
        let (chain, pk) = a.identity();
        let mut cfg = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinVerifier::pinned(b.public_key())))
        .with_client_auth_cert(chain, pk)
        .unwrap();
        cfg.alpn_protocols = vec![];
        let tcp = TcpStream::connect(addr).await.unwrap();
        let _ = tokio_rustls::TlsConnector::from(Arc::new(cfg))
            .connect(name(), tcp)
            .await;
        let err = server.await.unwrap().unwrap_err();
        assert!(matches!(err, LinkError::Alpn), "{err:?}");
    }
    // A server that selects no ALPN for our dialer.
    {
        let (l, addr) = listener().await;
        let (chain, pk) = b.identity();
        let mut cfg = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(chain, pk)
        .unwrap();
        cfg.alpn_protocols = vec![];
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(cfg));
        tokio::spawn(async move {
            let (tcp, _) = l.accept().await.unwrap();
            let _ = acceptor.accept(tcp).await;
        });
        let err = dial_tls(
            addr,
            client_config(&a, b.public_key()).unwrap(),
            HANDSHAKE_TIMEOUT,
        )
        .await
        .map(|_| ())
        .unwrap_err();
        assert!(matches!(err, LinkError::Alpn), "{err:?}");
    }
}

#[test]
fn configs_disable_resumption_and_early_data() {
    let (a, b) = (seed(1), seed(2));
    let client = client_config(&a, b.public_key()).unwrap();
    assert!(!client.enable_early_data);
    assert_eq!(client.alpn_protocols, vec![ALPN.to_vec()]);
    for server in [
        server_config_pinned(&b, a.public_key()).unwrap(),
        server_config_any_ed25519(&b).unwrap(),
    ] {
        assert_eq!(server.max_early_data_size, 0);
        assert_eq!(server.send_tls13_tickets, 0);
        assert_eq!(server.alpn_protocols, vec![ALPN.to_vec()]);
        assert!(!server.session_storage.can_cache());
    }
}

#[derive(Debug)]
struct Counting {
    inner: PinVerifier,
    calls: Arc<AtomicUsize>,
}

impl ServerCertVerifier for Counting {
    fn verify_server_cert(
        &self,
        e: &CertificateDer<'_>,
        i: &[CertificateDer<'_>],
        n: &ServerName<'_>,
        o: &[u8],
        t: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.verify_server_cert(e, i, n, o, t)
    }
    fn verify_tls12_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        ServerCertVerifier::verify_tls12_signature(&self.inner, m, c, d)
    }
    fn verify_tls13_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        ServerCertVerifier::verify_tls13_signature(&self.inner, m, c, d)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        ServerCertVerifier::supported_verify_schemes(&self.inner)
    }
}

#[derive(Debug)]
struct CountingClient {
    inner: PinVerifier,
    calls: Arc<AtomicUsize>,
}

impl ClientCertVerifier for CountingClient {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }
    fn verify_client_cert(
        &self,
        e: &CertificateDer<'_>,
        i: &[CertificateDer<'_>],
        t: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.verify_client_cert(e, i, t)
    }
    fn verify_tls12_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        ClientCertVerifier::verify_tls12_signature(&self.inner, m, c, d)
    }
    fn verify_tls13_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        ClientCertVerifier::verify_tls13_signature(&self.inner, m, c, d)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        ClientCertVerifier::supported_verify_schemes(&self.inner)
    }
}

#[tokio::test]
async fn a_second_connection_runs_the_full_handshake_again() {
    let (a, b) = (seed(1), seed(2));
    let (l, addr) = listener().await;
    let server_calls = Arc::new(AtomicUsize::new(0));
    let client_calls = Arc::new(AtomicUsize::new(0));
    let server_cfg = server_config_with_verifier(
        &b,
        Arc::new(CountingClient {
            inner: PinVerifier::pinned(a.public_key()),
            calls: server_calls.clone(),
        }),
    )
    .unwrap();
    let client_cfg = client_config_with_verifier(
        &a,
        Arc::new(Counting {
            inner: PinVerifier::pinned(b.public_key()),
            calls: client_calls.clone(),
        }),
    )
    .unwrap();
    tokio::spawn(async move {
        for _ in 0..2 {
            let (tcp, _) = l.accept().await.unwrap();
            let cfg = server_cfg.clone();
            tokio::spawn(async move {
                let (mut s, _) = accept_tls(tcp, cfg).await.unwrap();
                let _ = s.write_all(b"x").await;
                let _ = s.flush().await;
                let mut b = [0u8; 1];
                let _ = s.read(&mut b).await;
            });
        }
    });
    for round in 1..=2usize {
        let mut c = dial_tls(addr, client_cfg.clone(), HANDSHAKE_TIMEOUT)
            .await
            .unwrap();
        let mut b = [0u8; 1];
        c.read_exact(&mut b).await.unwrap();
        assert_eq!(client_calls.load(Ordering::SeqCst), round);
        assert_eq!(server_calls.load(Ordering::SeqCst), round);
        assert!(
            !c.get_ref()
                .1
                .handshake_kind()
                .is_some_and(|k| { matches!(k, rustls::HandshakeKind::Resumed) })
        );
    }
}

#[tokio::test]
async fn an_expired_or_misnamed_certificate_with_the_right_key_is_accepted() {
    let (a, b) = (seed(1), seed(2));
    let (l, addr) = listener().await;
    // The right key, a certificate that expired in 2001 and names someone else.
    let kp = rcgen::KeyPair::try_from(&b.to_pkcs8_der()[..]).unwrap();
    let mut params =
        rcgen::CertificateParams::new(vec!["someone-else.example".to_owned()]).unwrap();
    params.not_before = rcgen::date_time_ymd(2000, 1, 1);
    params.not_after = rcgen::date_time_ymd(2001, 1, 1);
    let cert = params.self_signed(&kp).unwrap();
    let mut cfg = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS13])
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![cert.der().clone()],
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(b.to_pkcs8_der().to_vec())),
    )
    .unwrap();
    cfg.alpn_protocols = vec![ALPN.to_vec()];
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(cfg));
    tokio::spawn(async move {
        let (tcp, _) = l.accept().await.unwrap();
        let _ = acceptor.accept(tcp).await;
    });
    let c = dial_tls(
        addr,
        client_config(&a, b.public_key()).unwrap(),
        HANDSHAKE_TIMEOUT,
    )
    .await
    .unwrap();
    assert_eq!(peer_key_of(c.get_ref().1), Some(b.public_key()));
}

// ---------------------------------------------------------- T2: preface

#[test]
fn negotiation_picks_the_highest_common_version() {
    assert_eq!(negotiate(&[1], &[1]), Ok(1));
    assert_eq!(negotiate(&[1, 2], &[1, 2, 3]), Ok(2));
    assert_eq!(negotiate(&[2, 1], &[1, 2]), Ok(2));
    assert_eq!(negotiate(&[1], &[2]), Err(UpdateSide::Runner));
    assert_eq!(negotiate(&[3], &[1, 2]), Err(UpdateSide::Wrapt));
    assert_eq!(negotiate(&[], &[1]), Err(UpdateSide::Runner));
    assert_eq!(SUPPORTED_VERSIONS, &[1, 2, 3]);
}

#[test]
fn the_wire_shapes_are_exact() {
    let p = Preface {
        versions: vec![1],
        agent: "wrapt-sandbox 0.1.0".into(),
        pairing: "pairing-1".into(),
    };
    assert_eq!(
        serde_json::to_string(&p).unwrap(),
        r#"{"versions":[1],"agent":"wrapt-sandbox 0.1.0","pairing":"pairing-1"}"#
    );
    let cases = [
        (
            PrefaceAnswer::Accepted {
                version: 1,
                state: AcceptedState::Pending,
            },
            r#"{"version":1,"state":"pending"}"#,
        ),
        (
            PrefaceAnswer::Accepted {
                version: 1,
                state: AcceptedState::Confirmed,
            },
            r#"{"version":1,"state":"confirmed"}"#,
        ),
        (
            PrefaceAnswer::Refused(Refusal::VersionUnsupported {
                supported: vec![1],
                update: UpdateSide::Runner,
            }),
            r#"{"refused":"link_version_unsupported","supported":[1],"update":"runner"}"#,
        ),
        (
            PrefaceAnswer::Refused(Refusal::VersionUnsupported {
                supported: vec![1, 2],
                update: UpdateSide::Wrapt,
            }),
            r#"{"refused":"link_version_unsupported","supported":[1,2],"update":"wrapt"}"#,
        ),
        (
            PrefaceAnswer::Refused(Refusal::PairingEnded {
                state: EndedState::Cancelled,
            }),
            r#"{"refused":"pairing_ended","state":"cancelled"}"#,
        ),
        (
            PrefaceAnswer::Refused(Refusal::PairingEnded {
                state: EndedState::Replaced,
            }),
            r#"{"refused":"pairing_ended","state":"replaced"}"#,
        ),
        (
            PrefaceAnswer::Refused(Refusal::PairingUnknown),
            r#"{"refused":"pairing_unknown"}"#,
        ),
    ];
    for (answer, json) in cases {
        assert_eq!(serde_json::to_string(&answer).unwrap(), json);
        assert_eq!(serde_json::from_str::<PrefaceAnswer>(json).unwrap(), answer);
    }
    assert!(serde_json::from_str::<PrefaceAnswer>(r#"{"refused":"nope"}"#).is_err());
}

// ------------------------------------------------------ T2: streams

struct TestPolicy {
    allowed: Mutex<HashSet<StreamKind>>,
    reachable: AtomicBool,
}

impl TestPolicy {
    fn all() -> Arc<Self> {
        Arc::new(Self {
            allowed: Mutex::new(
                [
                    StreamKind::Control,
                    StreamKind::ThreadCore,
                    StreamKind::Console,
                ]
                .into_iter()
                .collect(),
            ),
            reachable: AtomicBool::new(true),
        })
    }
}

#[async_trait::async_trait]
impl StreamPolicy for TestPolicy {
    fn allow(&self, kind: StreamKind) -> bool {
        self.allowed.lock().unwrap().contains(&kind)
    }
    async fn connect(
        &self,
        kind: StreamKind,
    ) -> std::io::Result<Box<dyn wrapt_runner_link::LinkIo>> {
        if !self.reachable.load(Ordering::SeqCst) {
            return Err(std::io::Error::other("target down"));
        }
        let (ours, theirs) = tokio::io::duplex(64 * 1024);
        match kind {
            StreamKind::ThreadCore => {
                tokio::spawn(async move {
                    let (mut r, mut w) = tokio::io::split(theirs);
                    let mut seen = Vec::new();
                    let mut buf = [0u8; 512];
                    while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
                        let n = r.read(&mut buf).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        seen.extend_from_slice(&buf[..n]);
                    }
                    let line = String::from_utf8_lossy(&seen)
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .to_owned();
                    let body = format!("echo: {line}");
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = w.write_all(resp.as_bytes()).await;
                    let _ = w.shutdown().await;
                });
            }
            _ => {
                tokio::spawn(async move {
                    let (mut r, mut w) = tokio::io::split(theirs);
                    let _ = tokio::io::copy(&mut r, &mut w).await;
                    let _ = w.shutdown().await;
                });
            }
        }
        Ok(Box::new(ours))
    }
}

fn preface(versions: &[u16]) -> Preface {
    Preface {
        versions: versions.to_vec(),
        agent: "wrapt-sandbox test".into(),
        pairing: "pairing-1".into(),
    }
}

async fn link_pair_with(
    runner_versions: &[u16],
    wrapt_versions: &'static [u16],
    check: PairingCheck,
    policy: Arc<TestPolicy>,
) -> (
    Result<(RunnerLink, u16, AcceptedState), LinkError>,
    Result<WraptLink, LinkError>,
) {
    let (a, b) = tokio::io::duplex(64 * 1024);
    let peer = seed(1).public_key();
    let wrapt = tokio::spawn(wrapt_start(
        b,
        peer,
        wrapt_versions,
        move |_p, _k| async move { check },
        policy,
    ));
    let runner = runner_start(a, &preface(runner_versions)).await;
    (runner, wrapt.await.unwrap())
}

async fn link_pair(policy: Arc<TestPolicy>) -> (RunnerLink, WraptLink) {
    let (r, w) = link_pair_with(&[1], &[1], PairingCheck::Confirmed, policy).await;
    let (runner, version, state) = r.unwrap();
    assert_eq!((version, state), (1, AcceptedState::Confirmed));
    (runner, w.unwrap())
}

#[tokio::test]
async fn the_wrapt_side_hands_the_check_the_preface_and_the_proven_key() {
    let (a, b) = tokio::io::duplex(64 * 1024);
    let peer = seed(4).public_key();
    let expect = peer.clone();
    let seen = Arc::new(Mutex::new(None));
    let seen2 = seen.clone();
    let wrapt = tokio::spawn(wrapt_start(
        b,
        peer,
        &[1],
        move |p, k| async move {
            *seen2.lock().unwrap() = Some((p, k));
            PairingCheck::Pending
        },
        TestPolicy::all(),
    ));
    let (_runner, v, state) = runner_start(a, &preface(&[1])).await.unwrap();
    assert_eq!((v, state), (1, AcceptedState::Pending));
    let _ = wrapt.await.unwrap().unwrap();
    let (p, k) = seen.lock().unwrap().clone().unwrap();
    assert_eq!(p.pairing, "pairing-1");
    assert_eq!(k, expect);
}

#[tokio::test]
async fn version_refusals_name_the_side_to_update() {
    let (r, w) = link_pair_with(&[1], &[2], PairingCheck::Confirmed, TestPolicy::all()).await;
    match r {
        Err(LinkError::Refused(Refusal::VersionUnsupported { supported, update })) => {
            assert_eq!((supported, update), (vec![2], UpdateSide::Runner));
        }
        other => panic!("{:?}", other.map(|_| ())),
    }
    assert!(matches!(
        w,
        Err(LinkError::Refused(Refusal::VersionUnsupported { .. }))
    ));
    let (r, _) = link_pair_with(&[3], &[1, 2], PairingCheck::Confirmed, TestPolicy::all()).await;
    match r {
        Err(LinkError::Refused(Refusal::VersionUnsupported { supported, update })) => {
            assert_eq!((supported, update), (vec![1, 2], UpdateSide::Wrapt));
        }
        other => panic!("{:?}", other.map(|_| ())),
    }
}

#[tokio::test]
async fn pairing_refusals_open_no_stream() {
    for (check, expect) in [
        (
            PairingCheck::Ended(EndedState::Cancelled),
            Refusal::PairingEnded {
                state: EndedState::Cancelled,
            },
        ),
        (
            PairingCheck::Ended(EndedState::Replaced),
            Refusal::PairingEnded {
                state: EndedState::Replaced,
            },
        ),
        (PairingCheck::Unknown, Refusal::PairingUnknown),
    ] {
        let (r, w) = link_pair_with(&[1], &[1], check, TestPolicy::all()).await;
        match r {
            Err(LinkError::Refused(got)) => assert_eq!(got, expect),
            other => panic!("{:?}", other.map(|_| ())),
        }
        assert!(matches!(w, Err(LinkError::Refused(ref got)) if *got == expect));
    }
}

#[tokio::test]
async fn an_oversize_or_malformed_preface_closes_the_link() {
    for bad in [
        vec![b'a'; PREFACE_MAX + 200],
        {
            let mut v = vec![b'a'; PREFACE_MAX + 200];
            v.push(b'\n');
            v
        },
        b"not json\n".to_vec(),
        b"{\"versions\":\"x\"}\n".to_vec(),
    ] {
        let (mut a, b) = tokio::io::duplex(8 * 1024);
        let wrapt = tokio::spawn(wrapt_start(
            b,
            seed(1).public_key(),
            &[1],
            |_p, _k| async { PairingCheck::Confirmed },
            TestPolicy::all(),
        ));
        let _ = a.write_all(&bad).await;
        let err = wrapt.await.unwrap().map(|_| ()).unwrap_err();
        assert!(
            matches!(err, LinkError::BadPreface(_) | LinkError::PrefaceTooLarge),
            "{err:?}"
        );
        // The connection is closed with no answer.
        let mut rest = Vec::new();
        let _ = a.read_to_end(&mut rest).await;
        assert!(rest.is_empty());
    }
}

async fn read_all<R: AsyncRead + Unpin>(r: &mut R) -> Vec<u8> {
    let mut out = Vec::new();
    r.read_to_end(&mut out).await.unwrap();
    out
}

#[tokio::test]
async fn thread_core_copies_an_http_exchange() {
    let (runner, _w) = link_pair(TestPolicy::all()).await;
    let mut s = runner.open(StreamKind::ThreadCore).await.unwrap();
    s.write_all(b"GET /v1/ping HTTP/1.1\r\nhost: core.example\r\n\r\n")
        .await
        .unwrap();
    let out = String::from_utf8(read_all(&mut s).await).unwrap();
    assert!(out.starts_with("HTTP/1.1 200 OK"), "{out}");
    assert!(out.ends_with("echo: GET /v1/ping HTTP/1.1"), "{out}");
}

#[tokio::test]
async fn console_copies_bytes_both_ways_with_a_half_close() {
    let (runner, _w) = link_pair(TestPolicy::all()).await;
    let s = runner.open(StreamKind::Console).await.unwrap();
    let payload: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    let (mut r, mut w) = tokio::io::split(s);
    let send = payload.clone();
    let writer = tokio::spawn(async move {
        w.write_all(&send).await.unwrap();
        w.shutdown().await.unwrap(); // half-close: the target sees EOF and answers EOF
    });
    let got = read_all(&mut r).await;
    writer.await.unwrap();
    assert_eq!(got, payload);
}

#[tokio::test]
async fn a_refused_kind_is_forbidden_and_an_unreachable_target_unavailable() {
    let policy = TestPolicy::all();
    policy.allowed.lock().unwrap().remove(&StreamKind::Console);
    let (runner, _w) = link_pair(policy.clone()).await;
    assert!(matches!(
        runner.open(StreamKind::Console).await,
        Err(OpenError::Forbidden)
    ));
    policy.reachable.store(false, Ordering::SeqCst);
    assert!(matches!(
        runner.open(StreamKind::Control).await,
        Err(OpenError::Unavailable)
    ));
    policy.reachable.store(true, Ordering::SeqCst);
    assert!(runner.open(StreamKind::Control).await.is_ok());
}

#[tokio::test]
async fn the_policy_is_evaluated_at_each_stream_opening() {
    let policy = TestPolicy::all();
    let (runner, _w) = link_pair(policy.clone()).await;
    assert!(runner.open(StreamKind::ThreadCore).await.is_ok());
    policy
        .allowed
        .lock()
        .unwrap()
        .remove(&StreamKind::ThreadCore);
    assert!(matches!(
        runner.open(StreamKind::ThreadCore).await,
        Err(OpenError::Forbidden)
    ));
    policy
        .allowed
        .lock()
        .unwrap()
        .insert(StreamKind::ThreadCore);
    assert!(runner.open(StreamKind::ThreadCore).await.is_ok());
}

#[tokio::test]
async fn a_hundred_concurrent_streams_pass() {
    let (runner, _w) = link_pair(TestPolicy::all()).await;
    let mut tasks = Vec::new();
    for i in 0..100u32 {
        let runner = runner.clone();
        tasks.push(tokio::spawn(async move {
            let mut s = runner.open(StreamKind::Control).await.unwrap();
            let msg = format!("stream {i}");
            s.write_all(msg.as_bytes()).await.unwrap();
            s.shutdown().await.unwrap();
            assert_eq!(read_all(&mut s).await, msg.as_bytes());
        }));
    }
    for t in tasks {
        t.await.unwrap();
    }
}

#[tokio::test]
async fn closing_the_wrapt_link_closes_the_runner_link() {
    let (runner, wrapt) = link_pair(TestPolicy::all()).await;
    assert!(!runner.is_closed());
    wrapt.close();
    tokio::time::timeout(Duration::from_secs(10), runner.closed())
        .await
        .unwrap();
    assert!(runner.is_closed());
    assert!(matches!(
        runner.open(StreamKind::Control).await,
        Err(OpenError::Closed)
    ));
    tokio::time::timeout(Duration::from_secs(10), wrapt.closed())
        .await
        .unwrap();
}

// ------------------------------------------------------- T2: backoff

#[test]
fn backoff_doubles_to_the_cap_with_bounded_jitter_and_resets() {
    let mut rng = StdRng::seed_from_u64(7);
    let mut b = Backoff::new(BackoffPreset::Live);
    let nominal = [1u64, 2, 4, 8, 16, 32, 60, 60, 60];
    for n in nominal {
        let d = b.next_delay(&mut rng).as_secs_f64();
        let (lo, hi) = (n as f64 * 0.8, n as f64 * 1.2);
        assert!(d >= lo - 1e-9 && d <= hi + 1e-9, "{d} not in [{lo}, {hi}]");
    }
    // A link that lived a minute resets; a short one does not.
    b.after_link(Duration::from_secs(5));
    let d = b.next_delay(&mut rng).as_secs_f64();
    assert!(d > 60.0 * 0.8 - 1e-9);
    b.after_link(Duration::from_secs(60));
    let d = b.next_delay(&mut rng).as_secs_f64();
    assert!((0.8 - 1e-9..=1.2 + 1e-9).contains(&d), "{d}");
    // The ended preset caps at ten minutes.
    let mut e = Backoff::new(BackoffPreset::Ended);
    let mut last = 0.0;
    for _ in 0..20 {
        last = e.next_delay(&mut rng).as_secs_f64();
    }
    assert!(
        (600.0 * 0.8 - 1e-9..=600.0 * 1.2 + 1e-9).contains(&last),
        "{last}"
    );
    // The same seed gives the same sequence.
    let mut r1 = StdRng::seed_from_u64(1);
    let mut r2 = StdRng::seed_from_u64(1);
    let (mut b1, mut b2) = (
        Backoff::new(BackoffPreset::Live),
        Backoff::new(BackoffPreset::Live),
    );
    for _ in 0..5 {
        assert_eq!(b1.next_delay(&mut r1), b2.next_delay(&mut r2));
    }
}

// ----------------------------------------------- T2: pinned TLS end to end

async fn serve_one(
    l: &TcpListener,
    own: &LinkKey,
    pinned: &PeerKey,
    policy: Arc<TestPolicy>,
    check: PairingCheck,
) -> Result<WraptLink, LinkError> {
    let (tcp, _) = l.accept().await.unwrap();
    let (tls, peer) = accept_tls(tcp, server_config_pinned(own, pinned.clone()).unwrap()).await?;
    wrapt_start(tls, peer, &[1], move |_p, _k| async move { check }, policy).await
}

#[tokio::test]
async fn the_runner_reconnects_after_the_server_drops_the_connection() {
    let (a, b) = (seed(1), seed(2));
    let (l, addr) = listener().await;
    let policy = TestPolicy::all();
    let server_policy = policy.clone();
    let (b2, a_pub) = (seed(2), a.public_key());
    let server = tokio::spawn(async move {
        // The first link is dropped at once; the second one stays.
        let first = serve_one(
            &l,
            &b2,
            &a_pub,
            server_policy.clone(),
            PairingCheck::Confirmed,
        )
        .await
        .unwrap();
        first.close();
        let second = serve_one(&l, &b2, &a_pub, server_policy, PairingCheck::Confirmed)
            .await
            .unwrap();
        second.closed().await;
    });
    let mut backoff = Backoff::with_millis(1, 5, 60_000);
    let mut rng = StdRng::seed_from_u64(3);
    let mut attempts = 0;
    let runner = loop {
        attempts += 1;
        assert!(attempts < 50, "never reconnected");
        let tls = dial_tls(
            addr,
            client_config(&a, b.public_key()).unwrap(),
            HANDSHAKE_TIMEOUT,
        )
        .await;
        if let Ok(tls) = tls
            && let Ok((link, _, _)) = runner_start(tls, &preface(&[1])).await
            && tokio::time::timeout(Duration::from_millis(500), link.closed())
                .await
                .is_err()
        {
            break link; // still up: this is the lasting one
        }
        tokio::time::sleep(backoff.next_delay(&mut rng)).await;
    };
    assert!(attempts >= 2, "the first link should have been dropped");
    let mut s = runner.open(StreamKind::Control).await.unwrap();
    s.write_all(b"again").await.unwrap();
    s.shutdown().await.unwrap();
    assert_eq!(read_all(&mut s).await, b"again");
    drop(s);
    drop(runner);
    let _ = tokio::time::timeout(Duration::from_secs(10), server).await;
}

#[tokio::test]
async fn a_newer_validated_link_replaces_the_older_and_failures_never_touch_it() {
    let a = seed(1);
    let (l, addr) = listener().await;
    let policy = TestPolicy::all();
    let slots: Arc<LinkSlots<String>> = Arc::new(LinkSlots::new());

    // Accept loop standing in for the hub: only a fully validated link is installed.
    let (b2, a_pub) = (seed(2), a.public_key());
    let hub_slots = slots.clone();
    let hub_policy = policy.clone();
    let rejects = Arc::new(AtomicUsize::new(0));
    let hub_rejects = rejects.clone();
    let hub = tokio::spawn(async move {
        loop {
            let (tcp, _) = l.accept().await.unwrap();
            let cfg = server_config_pinned(&b2, a_pub.clone()).unwrap();
            let slots = hub_slots.clone();
            let policy = hub_policy.clone();
            let rejects = hub_rejects.clone();
            tokio::spawn(async move {
                let Ok((tls, peer)) = accept_tls(tcp, cfg).await else {
                    rejects.fetch_add(1, Ordering::SeqCst);
                    return;
                };
                let check = |p: Preface, _k: PeerKey| async move {
                    if p.pairing == "pairing-1" {
                        PairingCheck::Confirmed
                    } else {
                        PairingCheck::Unknown
                    }
                };
                match wrapt_start(tls, peer, &[1], check, policy).await {
                    Ok(link) => {
                        slots.install("pairing-1".to_owned(), link);
                    }
                    Err(_) => {
                        rejects.fetch_add(1, Ordering::SeqCst);
                    }
                }
            });
        }
    });

    let connect = |own: LinkKey, pairing: &'static str| async move {
        let tls = dial_tls(
            addr,
            client_config(&own, seed(2).public_key()).unwrap(),
            HANDSHAKE_TIMEOUT,
        )
        .await?;
        let p = Preface {
            versions: vec![1],
            agent: "t".into(),
            pairing: pairing.into(),
        };
        runner_start(tls, &p).await.map(|(l, _, _)| l)
    };

    let first = connect(seed(1), "pairing-1").await.unwrap();
    let mut s = first.open(StreamKind::Control).await.unwrap();
    s.write_all(b"1").await.unwrap();
    s.shutdown().await.unwrap();
    assert_eq!(read_all(&mut s).await, b"1");

    // A client with another key fails TLS: the live link keeps serving.
    let bad_tls = connect(seed(9), "pairing-1").await;
    if let Ok(link) = bad_tls {
        // TLS 1.3 may let the dialer finish first; the preface never gets an answer.
        assert!(link.open(StreamKind::Control).await.is_err());
    }
    // A preface naming an unknown pairing is refused: the live link keeps serving.
    let unknown = connect(seed(1), "pairing-zzz").await;
    assert!(matches!(
        unknown.map(|_| ()),
        Err(LinkError::Refused(Refusal::PairingUnknown))
    ));
    let mut s = first.open(StreamKind::Control).await.unwrap();
    s.write_all(b"2").await.unwrap();
    s.shutdown().await.unwrap();
    assert_eq!(read_all(&mut s).await, b"2");
    assert!(!first.is_closed());
    assert!(rejects.load(Ordering::SeqCst) >= 2);

    // A validated newer link replaces the older one and closes it.
    let second = connect(seed(1), "pairing-1").await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), first.closed())
        .await
        .unwrap();
    let mut s = second.open(StreamKind::Control).await.unwrap();
    s.write_all(b"3").await.unwrap();
    s.shutdown().await.unwrap();
    assert_eq!(read_all(&mut s).await, b"3");
    assert!(slots.get(&"pairing-1".to_owned()).is_some());
    hub.abort();
}

#[tokio::test]
async fn tls_over_any_io_pins_the_keys() {
    let (a, b) = (seed(1), seed(2));
    let (x, y) = tokio::io::duplex(64 * 1024);
    let server = tokio::spawn({
        let cfg = server_config_pinned(&b, a.public_key()).unwrap();
        async move { tls_accept(y, cfg).await.map(|(_, k)| k) }
    });
    let c = tls_connect(
        x,
        client_config(&a, b.public_key()).unwrap(),
        HANDSHAKE_TIMEOUT,
    )
    .await
    .unwrap();
    assert_eq!(peer_key_of(c.get_ref().1), Some(b.public_key()));
    assert_eq!(server.await.unwrap().unwrap(), a.public_key());
}

// -------------------------------------------- T2: the HTTP upgrade (client)

#[cfg(feature = "client")]
mod upgrade {
    use super::*;
    use http_body_util::Empty;
    use hyper::{Request, Response, body::Bytes, service::service_fn};
    use hyper_util::rt::TokioIo;
    use wrapt_runner_link::upgrade_dial;

    #[tokio::test]
    async fn plain_http_is_refused_unless_loopback() {
        let err = upgrade_dial("http://core.example")
            .await
            .map(|_| ())
            .unwrap_err();
        assert!(matches!(err, LinkError::InsecureUrl), "{err:?}");
        let err = upgrade_dial("ftp://core.example")
            .await
            .map(|_| ())
            .unwrap_err();
        assert!(matches!(err, LinkError::InsecureUrl), "{err:?}");
    }

    #[tokio::test]
    async fn upgrade_dial_carries_pinned_tls_the_preface_and_a_stream() {
        let (a, b) = (seed(1), seed(2));
        let (l, addr) = listener().await;
        let policy = TestPolicy::all();
        let a_pub = a.public_key();
        let wrapt = tokio::spawn(async move {
            let (tcp, _) = l.accept().await.unwrap();
            let (tx, rx) = tokio::sync::oneshot::channel();
            let tx = Arc::new(Mutex::new(Some(tx)));
            let svc = service_fn(move |mut req: Request<hyper::body::Incoming>| {
                let tx = tx.clone();
                async move {
                    assert_eq!(req.uri().path(), "/api/internal/runner-link/v1");
                    assert_eq!(req.headers()["upgrade"], "wrapt-link");
                    let on = hyper::upgrade::on(&mut req);
                    tokio::spawn(async move {
                        if let Ok(up) = on.await
                            && let Some(tx) = tx.lock().unwrap().take()
                        {
                            let _ = tx.send(TokioIo::new(up));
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
            let conn = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(tcp), svc)
                .with_upgrades();
            tokio::spawn(conn);
            let io = rx.await.unwrap();
            let (tls, peer) = tls_accept(io, server_config_any_ed25519(&b).unwrap())
                .await
                .unwrap();
            assert_eq!(peer, a_pub);
            let link = wrapt_start(
                tls,
                peer,
                &[1],
                |_p, _k| async { PairingCheck::Confirmed },
                policy,
            )
            .await
            .unwrap();
            link.closed().await;
        });
        let up = upgrade_dial(&format!("http://{addr}")).await.unwrap();
        let tls = tls_connect(
            up,
            client_config(&a, seed(2).public_key()).unwrap(),
            HANDSHAKE_TIMEOUT,
        )
        .await
        .unwrap();
        let (runner, v, _) = runner_start(tls, &preface(&[1])).await.unwrap();
        assert_eq!(v, 1);
        let mut s = runner.open(StreamKind::Console).await.unwrap();
        s.write_all(b"through the upgrade").await.unwrap();
        s.shutdown().await.unwrap();
        assert_eq!(read_all(&mut s).await, b"through the upgrade");
        drop(s);
        drop(runner);
        let _ = tokio::time::timeout(Duration::from_secs(10), wrapt).await;
    }
}

#[tokio::test]
async fn a_refusal_that_could_not_be_written_is_a_transport_error_not_a_refusal() {
    // The runner sends its preface and goes away before the answer: Wrapt never delivered the
    // refusal, so the hub must not record the pairing end as told.
    let (mut a, b) = tokio::io::duplex(64 * 1024);
    a.write_all(&preface(&[1]).to_line().unwrap())
        .await
        .unwrap();
    drop(a);
    let result = wrapt_start(
        b,
        seed(1).public_key(),
        &[1],
        |_p, _k| async { PairingCheck::Ended(EndedState::Cancelled) },
        TestPolicy::all(),
    )
    .await;
    match result {
        Err(LinkError::Refused(refusal)) => panic!("reported delivered: {refusal:?}"),
        Err(_) => {}
        Ok(_) => panic!("a refused pairing opened a link"),
    }
}

#[tokio::test]
async fn a_refusal_the_runner_reads_is_reported_as_refused() {
    let (r, w) = link_pair_with(
        &[1],
        &[1],
        PairingCheck::Ended(EndedState::Cancelled),
        TestPolicy::all(),
    )
    .await;
    assert!(matches!(
        r,
        Err(LinkError::Refused(Refusal::PairingEnded { .. }))
    ));
    assert!(matches!(
        w,
        Err(LinkError::Refused(Refusal::PairingEnded { .. }))
    ));
}

// ------------------------------------------------ OV4g: version 2 and `moved`

fn notice(to: &str) -> MovedNotice {
    MovedNotice {
        to: to.into(),
        direction: MovedDirection::RunnerDials,
        local_certificate: false,
    }
}

#[tokio::test]
async fn two_current_ends_speak_the_newest_version_and_older_peers_still_speak_theirs() {
    let (r, w) = link_pair_with(
        SUPPORTED_VERSIONS,
        SUPPORTED_VERSIONS,
        PairingCheck::Confirmed,
        TestPolicy::all(),
    )
    .await;
    assert_eq!(r.unwrap().1, 3);
    assert_eq!(w.unwrap().version(), 3);
    let (r, w) = link_pair_with(
        &[1],
        SUPPORTED_VERSIONS,
        PairingCheck::Confirmed,
        TestPolicy::all(),
    )
    .await;
    assert_eq!(r.unwrap().1, 1);
    assert_eq!(w.unwrap().version(), 1);
    let (r, _) = link_pair_with(
        SUPPORTED_VERSIONS,
        &[1],
        PairingCheck::Confirmed,
        TestPolicy::all(),
    )
    .await;
    assert_eq!(r.unwrap().1, 1);
    let (r, _) = link_pair_with(
        SUPPORTED_VERSIONS,
        &[1, 2],
        PairingCheck::Confirmed,
        TestPolicy::all(),
    )
    .await;
    assert_eq!(r.unwrap().1, 2);
}

#[test]
fn the_moved_answer_wire_shape_is_exact() {
    let answer = PrefaceAnswer::Moved(MovedNotice {
        to: "https://wrapt.example".into(),
        direction: MovedDirection::WraptDials,
        local_certificate: true,
    });
    let json =
        r#"{"moved":"https://wrapt.example","direction":"wrapt_dials","local_certificate":true}"#;
    assert_eq!(serde_json::to_string(&answer).unwrap(), json);
    assert_eq!(serde_json::from_str::<PrefaceAnswer>(json).unwrap(), answer);
    // `local_certificate` defaults to false when absent.
    let short = r#"{"moved":"https://wrapt.example","direction":"runner_dials"}"#;
    assert_eq!(
        serde_json::from_str::<PrefaceAnswer>(short).unwrap(),
        PrefaceAnswer::Moved(notice("https://wrapt.example"))
    );
    assert!(serde_json::from_str::<PrefaceAnswer>(r#"{"moved":"https://x.example"}"#).is_err());
}

#[test]
fn a_moved_origin_must_be_https_or_loopback_http() {
    for ok in [
        "https://wrapt.example",
        "https://wrapt.example:8443/base",
        "http://127.0.0.1:8080",
        "http://localhost:3000",
        "http://[::1]:8080",
    ] {
        assert!(notice(ok).origin_is_valid(), "{ok}");
    }
    for bad in [
        "",
        "http://wrapt.example",
        "ftp://wrapt.example",
        "https://user@wrapt.example",
        "https://wrapt.example?x=1",
        "https://wrapt.example#f",
        "https://",
        "wrapt.example",
        "https://a b.example",
    ] {
        assert!(!notice(bad).origin_is_valid(), "{bad}");
    }
}

type MovedWrapt = tokio::task::JoinHandle<Result<MovedOutcome, LinkError>>;

/// Wrapt's side of an in-memory pipe: it answers `moved` to `https://new.example`.
fn moved_wrapt(check: PairingCheck) -> (tokio::io::DuplexStream, MovedWrapt) {
    let (a, b) = tokio::io::duplex(64 * 1024);
    let peer = seed(1).public_key();
    let wrapt = tokio::spawn(wrapt_answer_moved(
        b,
        peer,
        notice("https://new.example"),
        move |_p, _k| async move { check },
    ));
    (a, wrapt)
}

#[tokio::test]
async fn the_moved_answer_and_its_acknowledgement_round_trip() {
    let (io, wrapt) = moved_wrapt(PairingCheck::Confirmed);
    let RunnerStarted::Moved(pending) = runner_start_or_moved(io, &preface(&[1, 2])).await.unwrap()
    else {
        panic!("expected moved");
    };
    assert_eq!(pending.notice(), &notice("https://new.example"));
    pending.ack().await.unwrap();
    match wrapt.await.unwrap().unwrap() {
        MovedOutcome::Acked { preface } => assert_eq!(preface.pairing, "pairing-1"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_runner_that_closes_without_an_acknowledgement_is_not_acked() {
    let (io, wrapt) = moved_wrapt(PairingCheck::Confirmed);
    let RunnerStarted::Moved(pending) = runner_start_or_moved(io, &preface(&[1, 2])).await.unwrap()
    else {
        panic!("expected moved");
    };
    drop(pending);
    assert!(matches!(
        wrapt.await.unwrap().unwrap(),
        MovedOutcome::NotAcked { .. }
    ));
}

#[tokio::test]
async fn an_acknowledgement_for_another_address_is_not_an_acknowledgement() {
    let (mut io, wrapt) = moved_wrapt(PairingCheck::Confirmed);
    io.write_all(&preface(&[1, 2]).to_line().unwrap())
        .await
        .unwrap();
    let mut answer = Vec::new();
    let mut byte = [0u8; 1];
    while byte[0] != b'\n' {
        io.read_exact(&mut byte).await.unwrap();
        answer.push(byte[0]);
    }
    io.write_all(b"{\"moved_ack\":{\"to\":\"https://other.example\"}}\n")
        .await
        .unwrap();
    assert!(matches!(
        wrapt.await.unwrap().unwrap(),
        MovedOutcome::NotAcked { .. }
    ));
    // And a line that is not an acknowledgement at all.
    let (mut io, wrapt) = moved_wrapt(PairingCheck::Confirmed);
    io.write_all(&preface(&[1, 2]).to_line().unwrap())
        .await
        .unwrap();
    io.write_all(b"{\"hello\":1}\n").await.unwrap();
    assert!(matches!(
        wrapt.await.unwrap().unwrap(),
        MovedOutcome::NotAcked { .. }
    ));
}

#[tokio::test]
async fn a_version_1_runner_asked_to_move_is_told_to_update_the_runner() {
    let (io, wrapt) = moved_wrapt(PairingCheck::Confirmed);
    match runner_start_or_moved(io, &preface(&[1])).await {
        Err(LinkError::Refused(Refusal::VersionUnsupported { supported, update })) => {
            assert_eq!((supported, update), (vec![2], UpdateSide::Runner));
        }
        other => panic!("{:?}", other.map(|_| ())),
    }
    assert!(matches!(
        wrapt.await.unwrap().unwrap(),
        MovedOutcome::UpdateRequired { .. }
    ));
}

#[tokio::test]
async fn an_unknown_or_ended_pairing_gets_the_usual_refusal_instead_of_moved() {
    let (io, wrapt) = moved_wrapt(PairingCheck::Unknown);
    assert!(matches!(
        runner_start_or_moved(io, &preface(&[1, 2]))
            .await
            .map(|_| ()),
        Err(LinkError::Refused(Refusal::PairingUnknown))
    ));
    assert!(matches!(
        wrapt.await.unwrap().unwrap(),
        MovedOutcome::Unknown { .. }
    ));
    let (io, wrapt) = moved_wrapt(PairingCheck::Ended(EndedState::Cancelled));
    assert!(matches!(
        runner_start_or_moved(io, &preface(&[1, 2]))
            .await
            .map(|_| ()),
        Err(LinkError::Refused(Refusal::PairingEnded { .. }))
    ));
    assert!(matches!(
        wrapt.await.unwrap().unwrap(),
        MovedOutcome::Ended { .. }
    ));
}

#[tokio::test]
async fn the_plain_runner_start_reports_moved_as_an_error_not_a_link() {
    let (io, _wrapt) = moved_wrapt(PairingCheck::Confirmed);
    match runner_start(io, &preface(&[1, 2])).await {
        Err(LinkError::Moved(n)) => assert_eq!(n, notice("https://new.example")),
        other => panic!("{:?}", other.map(|_| ())),
    }
}

#[cfg(feature = "client")]
mod moved_upgrade {
    use super::*;
    use http_body_util::Empty;
    use hyper::{Request, Response, body::Bytes, service::service_fn};
    use hyper_util::rt::TokioIo;
    use wrapt_runner_link::upgrade::{UpgradeTls, upgrade_dial_with};

    /// An https upgrade server whose outer certificate is self-signed (a home network's own
    /// authority); the inner pinned TLS runs with `key`. Returns its URL.
    async fn outer_self_signed_server(key: LinkKey) -> String {
        let kp = rcgen::KeyPair::generate().unwrap();
        let cert = rcgen::CertificateParams::new(vec!["localhost".to_owned()])
            .unwrap()
            .self_signed(&kp)
            .unwrap();
        let der = cert.der().clone();
        let pkcs8 = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(kp.serialize_der()));
        let mut config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![der], pkcs8)
        .unwrap();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let (l, addr) = listener().await;
        let key = Arc::new(key);
        tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = l.accept().await else {
                    return;
                };
                let (acceptor, key) = (acceptor.clone(), key.clone());
                tokio::spawn(async move {
                    let Ok(tls) = acceptor.accept(tcp).await else {
                        return;
                    };
                    let svc = service_fn(move |mut req: Request<hyper::body::Incoming>| {
                        let key = key.clone();
                        async move {
                            let on = hyper::upgrade::on(&mut req);
                            tokio::spawn(async move {
                                let Ok(up) = on.await else { return };
                                let _ = tls_accept(
                                    TokioIo::new(up),
                                    server_config_any_ed25519(&key).unwrap(),
                                )
                                .await;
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
        format!("https://localhost:{}", addr.port())
    }

    #[tokio::test]
    async fn a_self_signed_outer_certificate_is_refused_by_default() {
        let url = outer_self_signed_server(seed(2)).await;
        assert!(
            upgrade_dial_with(&url, UpgradeTls::PublicChain)
                .await
                .is_err()
        );
        assert!(wrapt_runner_link::upgrade_dial(&url).await.is_err());
    }

    #[tokio::test]
    async fn any_certificate_outside_still_needs_the_pinned_key_inside() {
        let url = outer_self_signed_server(seed(2)).await;
        let a = seed(1);
        let up = upgrade_dial_with(&url, UpgradeTls::AnyCertificate)
            .await
            .unwrap();
        let tls = tls_connect(
            up,
            client_config(&a, seed(2).public_key()).unwrap(),
            HANDSHAKE_TIMEOUT,
        )
        .await
        .unwrap();
        assert_eq!(peer_key_of(tls.get_ref().1), Some(seed(2).public_key()));
        // Another inner key is refused.
        let up = upgrade_dial_with(&url, UpgradeTls::AnyCertificate)
            .await
            .unwrap();
        let err = tls_connect(
            up,
            client_config(&a, seed(3).public_key()).unwrap(),
            HANDSHAKE_TIMEOUT,
        )
        .await
        .map(|_| ())
        .unwrap_err();
        assert!(matches!(err, LinkError::KeyRefused), "{err:?}");
    }
}
