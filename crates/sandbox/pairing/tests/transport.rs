//! OV4b T1: the machine router and Wrapt's dial, over a real loopback socket.
#![cfg(all(feature = "server", feature = "client"))]
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};

use serde_json::json;
use wrapt_runner_pairing::{
    Joined, LinkDirection, LinkInfo, MachineKey, MachineSession, Metadata, PairingCode,
    client::{PairError, pair_with_machine, pair_with_machine_v2},
    server::machine_router_with_interval,
};

fn now() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000)
}

fn meta() -> Metadata {
    Metadata {
        hostname: "build-1.example".into(),
        kind: "docker".into(),
        backend_identity: "docker:ABCD".into(),
        capabilities: json!({"docker_in_thread": false}),
        docker_host: "unix:///var/run/docker.sock".into(),
        k8s: None,
        link: None,
    }
}

struct Machine {
    addr: SocketAddr,
    code: PairingCode,
    key: Arc<MachineKey>,
    joined: Arc<Mutex<Vec<Joined>>>,
}

async fn machine(interval: Duration) -> Machine {
    let key = Arc::new(MachineKey::generate().unwrap());
    let session = Arc::new(Mutex::new(MachineSession::new(now()).unwrap()));
    let code = session.lock().unwrap().current_code(now()).unwrap();
    let joined = Arc::new(Mutex::new(Vec::new()));
    let sink = joined.clone();
    let app = machine_router_with_interval(
        session,
        key.clone(),
        meta,
        move |j| sink.lock().unwrap().push(j),
        now,
        interval,
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    Machine {
        addr,
        code,
        key,
        joined,
    }
}

fn http() -> reqwest::Client {
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

#[tokio::test]
async fn pairing_completes_with_the_right_code() {
    let m = machine(Duration::ZERO).await;
    let v = pair_with_machine(
        &http(),
        &m.addr.to_string(),
        &m.code,
        "https://core.example",
        "pair-1",
    )
    .await
    .unwrap();
    assert_eq!(v.fingerprint, m.key.fingerprint());
    assert_eq!(v.metadata, meta());
    let joined = m.joined.lock().unwrap().clone();
    assert_eq!(
        joined,
        vec![Joined {
            core_url: "https://core.example".into(),
            pairing_id: "pair-1".into(),
            link: None
        }]
    );
    // The code worked once.
    let again = pair_with_machine(
        &http(),
        &m.addr.to_string(),
        &m.code,
        "https://core.example",
        "pair-2",
    )
    .await;
    assert!(matches!(again, Err(PairError::CodeInvalid)), "{again:?}");
}

#[tokio::test]
async fn wrong_code_is_refused_with_403() {
    let m = machine(Duration::ZERO).await;
    let wrong = PairingCode::generate().unwrap();
    let r = pair_with_machine(
        &http(),
        &m.addr.to_string(),
        &wrong,
        "https://core.example",
        "p",
    )
    .await;
    assert!(matches!(r, Err(PairError::CodeInvalid)), "{r:?}");
    assert!(m.joined.lock().unwrap().is_empty());
    // The machine still takes the right code.
    pair_with_machine(
        &http(),
        &m.addr.to_string(),
        &m.code,
        "https://core.example",
        "p",
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn hello_is_rate_limited_per_source() {
    let m = machine(Duration::from_secs(1)).await;
    let wrong = PairingCode::generate().unwrap();
    let first = pair_with_machine(
        &http(),
        &m.addr.to_string(),
        &wrong,
        "https://c.example",
        "p",
    )
    .await;
    assert!(matches!(first, Err(PairError::CodeInvalid)));
    let second = pair_with_machine(
        &http(),
        &m.addr.to_string(),
        &wrong,
        "https://c.example",
        "p",
    )
    .await;
    assert!(matches!(second, Err(PairError::RateLimited)), "{second:?}");
}

#[tokio::test]
async fn unreachable_machine_and_oversized_body() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let dead = listener.local_addr().unwrap();
    drop(listener);
    let code = PairingCode::generate().unwrap();
    let r = pair_with_machine(&http(), &dead.to_string(), &code, "https://c.example", "p").await;
    assert!(matches!(r, Err(PairError::Unreachable(_))), "{r:?}");

    let m = machine(Duration::ZERO).await;
    let big = "x".repeat(20 * 1024);
    let resp = http()
        .post(format!("http://{}/wrapt-pairing/v1/hello", m.addr))
        .header("content-type", "application/json")
        .body(format!(r#"{{"protocol":"pair.v1","wrapt_nonce":"{big}"}}"#))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 413);
}

#[tokio::test]
async fn v2_pairing_records_the_link_and_an_ov4b_machine_is_a_protocol_mismatch() {
    let m = machine(Duration::ZERO).await;
    let link = LinkInfo {
        direction: LinkDirection::WraptDials,
        wrapt_key: MachineKey::generate().unwrap().public_line(),
    };
    let v = pair_with_machine_v2(
        &http(),
        &m.addr.to_string(),
        &m.code,
        "",
        "pair-2",
        link.clone(),
    )
    .await
    .unwrap();
    assert_eq!(v.fingerprint, m.key.fingerprint());
    let joined = m.joined.lock().unwrap().clone();
    assert_eq!(joined.len(), 1);
    assert_eq!(joined[0].link, Some(link.clone()));

    // An OV4b machine answers `protocol_mismatch` to `pair.v2`.
    let app = axum::Router::new().route(
        "/wrapt-pairing/v1/hello",
        axum::routing::post(|| async {
            (
                axum::http::StatusCode::BAD_REQUEST,
                axum::Json(json!({"code": "protocol_mismatch"})),
            )
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let r = pair_with_machine_v2(&http(), &addr.to_string(), &m.code, "", "p", link).await;
    assert!(matches!(r, Err(PairError::ProtocolMismatch)), "{r:?}");
}
