//! OV4g G (plan D2, D4, task 13): the move client accepts a target's certificate without a public
//! chain only for an attempt that reaches it `via` the home network. The target is a real fresh
//! server behind a TLS listener with its own self-signed certificate on loopback; the source is a
//! full app with the real HTTP transports. The move's MACs still decide: a wrong code fails
//! `hello` even with the certificate accepted.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::http::StatusCode;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use wrapt_app::relocation::follow::attempt_is_home_network;
use wrapt_relocation::crypto::{hex_encode, sha256};

use crate::fx::World;
use crate::servers::start_target;
use crate::tgt::Target;

/// A fictional setup code of the target; only its hash is configured there.
const CODE: &str = "wsetup_ZmljdGlvbmFsLWhvbWUtbmV0d29yay1jb2RlLTEyMzQ1";
const OTHER: &str = "wsetup_QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVowMTIzNDU";

/// Accepts TCP connections and answers the TLS handshake with one certificate.
struct TlsListener {
    tcp: TcpListener,
    acceptor: TlsAcceptor,
}

impl axum::serve::Listener for TlsListener {
    type Io = tokio_rustls::server::TlsStream<tokio::net::TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let Ok((stream, addr)) = self.tcp.accept().await else {
                continue;
            };
            if let Ok(tls) = self.acceptor.accept(stream).await {
                return (tls, addr);
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.tcp.local_addr()
    }
}

/// The target's HTTP stack served over TLS with a certificate no public authority signed.
/// Returns the origin (`https://127.0.0.1:<port>`).
pub(crate) async fn serve_self_signed(target: &Target) -> String {
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let certified = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).unwrap();
    let chain = vec![CertificateDer::from(certified.cert.der().to_vec())];
    let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(
        certified.signing_key.serialize_der(),
    ));
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .unwrap();
    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = tcp.local_addr().unwrap().port();
    let listener = TlsListener {
        tcp,
        acceptor: TlsAcceptor::from(Arc::new(config)),
    };
    let app = target.wire.0.lock().unwrap().clone();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app.into_make_service()).await;
    });
    format!("https://127.0.0.1:{port}")
}

fn hash() -> String {
    hex_encode(&sha256(CODE.as_bytes()))
}

/// A source with the real transports, and a target behind a self-signed certificate.
async fn world() -> (World, Target, String) {
    let target = start_target(&hash()).await;
    let origin = serve_self_signed(&target).await;
    let w = Box::pin(World::with_hooks(&[], |_| {}, None)).await;
    (w, target, origin)
}

async fn connect(w: &World, body: Value) -> (StatusCode, Value) {
    let response = crate::support::send(
        &w.http,
        w.maya
            .req("POST", "/api/v1/admin/move/target:connect", Some(body)),
        None,
    )
    .await;
    let status = response.status();
    (status, crate::support::body_json(response).await)
}

async fn attempts(w: &World) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM relocation.attempt")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_self_signed_target_is_accepted_only_for_a_home_network_attempt() {
    let (w, _target, origin) = world().await;
    let link = format!("{origin}/setup#token={CODE}");

    // Without the tick the certificate is checked as always, and a certificate no public authority
    // signed is refused: the server cannot be reached.
    let (status, body) = connect(&w, json!({"setup_link": link})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reason"], "target_unreachable", "{body}");
    assert_eq!(attempts(&w).await, 0);

    // With the tick it is accepted, and the move is a draft that remembers how it got there.
    let (status, body) = connect(&w, json!({"setup_link": link, "home_network": true})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["attempt"]["state"], "draft");
    assert_eq!(body["attempt"]["target"]["via"], "home_network");
    assert_eq!(body["attempt"]["target"]["address"], origin);
    assert_eq!(body["attempt"]["target"]["server"], Value::Null);
    let (via, address): (Option<String>, String) =
        sqlx::query_as("SELECT via, target_address FROM relocation.attempt")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(via.as_deref(), Some("home_network"));
    assert_eq!(address, origin);

    // The runners' follow reads the same fact: the new origin's certificate is a local one.
    let attempts_repo = w.t.app.platform.move_attempts();
    let id: uuid::Uuid = sqlx::query_scalar("SELECT id FROM relocation.attempt")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert!(attempt_is_home_network(&attempts_repo, id).await);
}

#[tokio::test]
async fn a_wrong_code_still_fails_hello_when_the_certificate_is_accepted() {
    let (w, _target, origin) = world().await;
    let (status, body) = connect(
        &w,
        json!({"setup_link": format!("{origin}/setup#token={OTHER}"), "home_network": true}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        matches!(body["reason"].as_str(), Some("unknown_code" | "bad_mac")),
        "{body}"
    );
    assert_eq!(attempts(&w).await, 0);
}

#[tokio::test]
async fn a_pasted_private_https_link_without_the_tick_is_verified_as_today() {
    let (w, _target, origin) = world().await;
    // The address form of the same thing: an address and a code.
    let (status, body) = connect(&w, json!({"address": origin, "code": CODE})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reason"], "target_unreachable", "{body}");
    assert_eq!(attempts(&w).await, 0);
}

#[tokio::test]
async fn the_tick_on_a_public_or_plain_address_is_refused() {
    let (w, _target, _origin) = world().await;
    for link in [
        format!("https://wrapt.example.com/setup#token={CODE}"),
        format!("https://203.0.113.10/setup#token={CODE}"),
        format!("http://192.168.1.20/setup#token={CODE}"),
    ] {
        let (status, body) = connect(&w, json!({"setup_link": link, "home_network": true})).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{link}: {body}");
        assert_eq!(body["reason"], "move_address_invalid", "{link}: {body}");
    }
    // A private address passes the check (the connect itself then fails: nothing listens).
    let (status, body) = connect(
        &w,
        json!({"setup_link": "https://127.0.0.1:9/setup#token=wsetup_x", "home_network": true}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reason"], "target_unreachable", "{body}");
    assert_eq!(attempts(&w).await, 0);
}
