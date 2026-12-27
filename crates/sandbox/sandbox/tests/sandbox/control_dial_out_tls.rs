//! OS4c T3: the relay listener over loopback mTLS with a real tunnel CA.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{net::SocketAddr, sync::Arc, time::Duration};
use tokio::{net::TcpListener, task::JoinHandle, time::timeout};
use tokio_stream::wrappers::ReceiverStream;
use tokio_util::sync::CancellationToken;
use tonic::{
    Streaming,
    transport::{Certificate, Channel, ClientTlsConfig, Identity},
};
use wrapt_runner_api::provider::*;
use wrapt_sandbox::{
    GuestLink,
    control::{
        ControlClock,
        dial_out::{DialOutLink, RelayListenerConfig, RelayRegistry, serve},
    },
};
use wrapt_tunnel_api::{
    TunnelCa, TunnelIdentity,
    proto::{Chunk, chunk, guest_relay_client::GuestRelayClient},
};

const DNS: &str = "relay.example";

fn now() -> jiff::Timestamp {
    use wrapt_core::time::Clock;
    wrapt_core::time::SystemClock.now().as_jiff()
}

struct Relay {
    addr: SocketAddr,
    ca: Arc<TunnelCa>,
    registry: RelayRegistry,
    stop: CancellationToken,
    task: JoinHandle<Result<(), String>>,
}

impl Relay {
    async fn start(renew_after: Duration) -> Self {
        let ca = Arc::new(TunnelCa::generate(now()).unwrap());
        let registry = RelayRegistry::new(8);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = CancellationToken::new();
        let mut config = RelayListenerConfig::new(DNS);
        config.server_cert_renew_after = renew_after;
        let task = tokio::spawn(serve(
            listener,
            ca.clone(),
            registry.clone(),
            config,
            ControlClock::new(now()),
            stop.clone(),
        ));
        Self {
            addr,
            ca,
            registry,
            stop,
            task,
        }
    }
    fn link(&self, wait: Duration) -> DialOutLink {
        DialOutLink::new(self.registry.clone(), wait)
    }
}

struct Guest {
    tx: tokio::sync::mpsc::Sender<Chunk>,
    rx: Streaming<Chunk>,
}

async fn dial(
    addr: SocketAddr,
    trust: &TunnelCa,
    signer: &TunnelCa,
    who: &TunnelIdentity,
) -> Result<Guest, tonic::Status> {
    let issued = signer.issue_client(who, now()).unwrap();
    let tls = ClientTlsConfig::new()
        .ca_certificate(Certificate::from_pem(trust.cert_pem()))
        .domain_name(DNS)
        .identity(Identity::from_pem(issued.cert_pem, issued.key_pem));
    let channel = Channel::from_shared(format!("https://{addr}"))
        .unwrap()
        .tls_config(tls)
        .unwrap()
        .connect()
        .await
        .map_err(|e| tonic::Status::unavailable(e.to_string()))?;
    let (tx, outgoing) = tokio::sync::mpsc::channel(8);
    let response = GuestRelayClient::new(channel)
        .attach(ReceiverStream::new(outgoing))
        .await?;
    Ok(Guest {
        tx,
        rx: response.into_inner(),
    })
}

fn who(sandbox: &str, thread: &str) -> TunnelIdentity {
    TunnelIdentity::new(sandbox, thread, "harness-m-one").unwrap()
}

fn machine(sandbox: &str, thread: &str) -> Machine {
    Machine {
        id: "harness-m-one".parse().unwrap(),
        sandbox: sandbox.parse().unwrap(),
        zone: Zone::local(),
        launch: LaunchSettings {
            size: Size::FourX16,
            channel: ImageChannel::Stable,
            thread: Some(thread.parse().unwrap()),
        },
        limits: Limits {
            cpus: 4,
            memory_mib: 6144,
        },
        image: ImageRef {
            reference: "example/thread:stable".into(),
            id: "sha256:example".into(),
        },
        address: None,
    }
}

fn data(text: &str) -> Chunk {
    Chunk {
        msg: Some(chunk::Msg::Data(text.as_bytes().to_vec())),
    }
}

async fn read_line(guest: &mut Guest) -> String {
    let mut text = String::new();
    while !text.ends_with('\n') {
        let chunk = timeout(Duration::from_secs(5), guest.rx.message())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if let Some(chunk::Msg::Data(bytes)) = chunk.msg {
            text.push_str(&String::from_utf8(bytes).unwrap());
        }
    }
    text
}

async fn until_parked(registry: &RelayRegistry, count: usize) {
    for _ in 0..200 {
        if registry.parked() == count {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("registry never reached {count} parked attaches");
}

#[tokio::test]
async fn a_guest_round_trips_through_dial_out_link_over_mtls() {
    let relay = Relay::start(Duration::from_secs(3600)).await;
    let mut guest = dial(relay.addr, &relay.ca, &relay.ca, &who("th-12", "TH-12"))
        .await
        .unwrap();
    guest.tx.send(data("{\"t\":\"hello\"}\n")).await.unwrap();
    until_parked(&relay.registry, 1).await;
    let mut session = relay
        .link(Duration::from_secs(5))
        .open(&machine("th-12", "TH-12"))
        .await
        .unwrap();
    assert_eq!(session.rx.recv().await.unwrap(), "{\"t\":\"hello\"}");
    session
        .tx
        .send("{\"t\":\"hello_ack\"}".into())
        .await
        .unwrap();
    assert_eq!(read_line(&mut guest).await, "{\"t\":\"hello_ack\"}\n");
    relay.stop.cancel();
}

#[tokio::test]
async fn a_client_certificate_from_another_ca_is_refused() {
    let relay = Relay::start(Duration::from_secs(3600)).await;
    let rogue = TunnelCa::generate(now()).unwrap();
    let result = dial(relay.addr, &relay.ca, &rogue, &who("th-12", "TH-12")).await;
    assert!(
        result.is_err(),
        "a certificate from another CA must not attach"
    );
    assert_eq!(relay.registry.parked(), 0);
    relay.stop.cancel();
}

#[tokio::test]
async fn a_certificate_for_one_sandbox_never_reaches_another() {
    let relay = Relay::start(Duration::from_secs(3600)).await;
    let _guest = dial(relay.addr, &relay.ca, &relay.ca, &who("th-12", "TH-12"))
        .await
        .unwrap();
    until_parked(&relay.registry, 1).await;
    let Err(error) = relay
        .link(Duration::from_millis(300))
        .open(&machine("th-99", "TH-99"))
        .await
    else {
        panic!("sandbox B must not receive sandbox A's guest");
    };
    assert!(matches!(error, SandboxError::Timeout(_)), "{error:?}");
    assert_eq!(relay.registry.parked(), 1);
    relay.stop.cancel();
}

#[tokio::test]
async fn a_guest_that_disconnects_while_parked_frees_its_slot() {
    let relay = Relay::start(Duration::from_secs(3600)).await;
    let guest = dial(relay.addr, &relay.ca, &relay.ca, &who("th-12", "TH-12"))
        .await
        .unwrap();
    until_parked(&relay.registry, 1).await;
    drop(guest);
    until_parked(&relay.registry, 0).await;
    relay.stop.cancel();
}

#[tokio::test]
async fn a_parked_guest_with_a_full_input_buffer_frees_its_slot_when_it_disconnects() {
    let relay = Relay::start(Duration::from_secs(3600)).await;
    let guest = dial(relay.addr, &relay.ca, &relay.ca, &who("th-12", "TH-12"))
        .await
        .unwrap();
    until_parked(&relay.registry, 1).await;
    // Nobody opens the attach, so the inbound buffer (16 chunks) fills and the pump blocks.
    let tx = guest.tx.clone();
    let sender = tokio::spawn(async move {
        for n in 0..64 {
            if tx.send(data(&format!("chunk {n}\n"))).await.is_err() {
                break;
            }
        }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    sender.abort();
    drop(guest);
    until_parked(&relay.registry, 0).await;
    relay.stop.cancel();
}

#[tokio::test]
async fn a_dropped_guest_redials_with_the_same_certificate_and_the_next_open_gets_it() {
    let relay = Relay::start(Duration::from_secs(3600)).await;
    let id = who("th-12", "TH-12");
    let first = dial(relay.addr, &relay.ca, &relay.ca, &id).await.unwrap();
    first.tx.send(data("{\"n\":1}\n")).await.unwrap();
    let link = relay.link(Duration::from_secs(5));
    let mut one = link.open(&machine("th-12", "TH-12")).await.unwrap();
    assert_eq!(one.rx.recv().await.unwrap(), "{\"n\":1}");
    drop(first);
    assert!(
        timeout(Duration::from_secs(5), one.rx.recv())
            .await
            .unwrap()
            .is_none(),
        "the dropped connection ends the session"
    );
    let second = dial(relay.addr, &relay.ca, &relay.ca, &id).await.unwrap();
    second.tx.send(data("{\"n\":2}\n")).await.unwrap();
    let mut two = link.open(&machine("th-12", "TH-12")).await.unwrap();
    assert_eq!(two.rx.recv().await.unwrap(), "{\"n\":2}");
    relay.stop.cancel();
}

#[tokio::test]
async fn the_server_certificate_is_renewed_per_generation_and_new_guests_still_attach() {
    let relay = Relay::start(Duration::from_millis(100)).await;
    tokio::time::sleep(Duration::from_millis(450)).await;
    let _guest = dial(relay.addr, &relay.ca, &relay.ca, &who("th-12", "TH-12"))
        .await
        .unwrap();
    until_parked(&relay.registry, 1).await;
    relay.stop.cancel();
    timeout(Duration::from_secs(5), relay.task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}
