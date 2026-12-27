//! OS4c dial-out relay: the registry and `DialOutLink` in process (T2), then over loopback mTLS (T3).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;
use tokio::time::timeout;
use wrapt_runner_api::provider::*;
use wrapt_sandbox::{
    GuestLink, GuestSession,
    control::dial_out::{DialOutLink, GuestEnd, RelayRefusal, RelayRegistry},
};
use wrapt_tunnel_api::{
    TunnelIdentity,
    proto::{Chunk, End, chunk},
};

fn identity(sandbox: &str, thread: &str, machine: &str) -> TunnelIdentity {
    TunnelIdentity::new(sandbox, thread, machine).unwrap()
}

fn machine(sandbox: &str, thread: &str, id: &str) -> Machine {
    Machine {
        id: id.parse().unwrap(),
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

fn machine_a() -> Machine {
    machine("th-12", "TH-12", "harness-m-one")
}

fn data(text: &str) -> Chunk {
    Chunk {
        msg: Some(chunk::Msg::Data(text.as_bytes().to_vec())),
    }
}

/// Reads chunks until a newline: the sender writes a line and its delimiter separately.
async fn guest_text(guest: &mut GuestEnd) -> String {
    let mut text = String::new();
    while !text.ends_with('\n') {
        let chunk = timeout(Duration::from_secs(5), guest.to_guest.recv())
            .await
            .unwrap()
            .unwrap();
        match chunk.msg {
            Some(chunk::Msg::Data(bytes)) => text.push_str(&String::from_utf8(bytes).unwrap()),
            other => panic!("expected data, got {other:?}"),
        }
    }
    text
}

async fn open(link: &DialOutLink, m: &Machine) -> GuestSession {
    link.open(m).await.unwrap()
}

#[tokio::test]
async fn a_parked_guest_that_disconnects_frees_its_slot() {
    let registry = RelayRegistry::new(1);
    let guest = registry
        .attach(identity("th-12", "TH-12", "harness-m-one"))
        .unwrap();
    assert_eq!(registry.parked(), 1);
    assert!(matches!(
        registry.attach(identity("th-13", "TH-13", "harness-m-two")),
        Err(RelayRefusal::Full)
    ));
    drop(guest);
    assert_eq!(registry.parked(), 0);
    registry
        .attach(identity("th-13", "TH-13", "harness-m-two"))
        .unwrap();
}

#[tokio::test]
async fn the_cleanup_of_a_replaced_attach_leaves_the_newer_attach_in_place() {
    let registry = RelayRegistry::new(4);
    let id = identity("th-12", "TH-12", "harness-m-one");
    let mut first = registry.attach(id.clone()).unwrap();
    let mut second = registry.attach(id).unwrap();
    assert_eq!(registry.parked(), 1);
    // The replaced attach is closed: the guest sees its stream end.
    assert!(first.to_guest.recv().await.is_none());
    drop(first);
    assert_eq!(
        registry.parked(),
        1,
        "old cleanup must not remove the replacement"
    );
    let link = DialOutLink::new(registry.clone(), Duration::from_secs(5));
    let session = open(&link, &machine_a()).await;
    session.tx.send("{\"t\":\"ping\"}".into()).await.unwrap();
    assert_eq!(guest_text(&mut second).await, "{\"t\":\"ping\"}\n");
}

#[tokio::test]
async fn lines_round_trip_both_ways_with_eof_and_close() {
    let registry = RelayRegistry::new(4);
    let mut guest = registry
        .attach(identity("th-12", "TH-12", "harness-m-one"))
        .unwrap();
    let link = DialOutLink::new(registry.clone(), Duration::from_secs(5));
    let mut session = open(&link, &machine_a()).await;
    assert_eq!(
        registry.parked(),
        0,
        "a delivered attach is no longer parked"
    );

    session
        .tx
        .send("{\"t\":\"hello_ack\"}".into())
        .await
        .unwrap();
    assert_eq!(guest_text(&mut guest).await, "{\"t\":\"hello_ack\"}\n");

    guest
        .from_guest
        .send(data("{\"t\":\"hello\"}\n"))
        .await
        .unwrap();
    assert_eq!(session.rx.recv().await.unwrap(), "{\"t\":\"hello\"}");

    // Dropping the sender ends the guest's input: End, then the stream closes.
    drop(session.tx);
    let end = guest.to_guest.recv().await.unwrap();
    assert_eq!(
        end,
        Chunk {
            msg: Some(chunk::Msg::End(End { code: 0 }))
        }
    );
    assert!(guest.to_guest.recv().await.is_none());
    // The guest ending its side closes rx.
    drop(guest);
    assert!(
        timeout(Duration::from_secs(5), session.rx.recv())
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn a_credential_for_one_sandbox_never_reaches_another() {
    let registry = RelayRegistry::new(4);
    let _guest = registry
        .attach(identity("th-12", "TH-12", "harness-m-one"))
        .unwrap();
    let link = DialOutLink::new(registry.clone(), Duration::from_millis(200));
    let Err(error) = link.open(&machine("th-99", "TH-99", "harness-m-one")).await else {
        panic!("sandbox B must not receive sandbox A's attach");
    };
    assert!(matches!(error, SandboxError::Timeout(_)), "{error:?}");
    assert!(error.is_retryable());
    assert_eq!(registry.parked(), 1, "A's attach is still parked for A");
    open(&link, &machine_a()).await;
}

#[tokio::test]
async fn another_machine_incarnation_is_not_delivered_either() {
    let registry = RelayRegistry::new(4);
    let _guest = registry
        .attach(identity("th-12", "TH-12", "harness-m-one"))
        .unwrap();
    let link = DialOutLink::new(registry.clone(), Duration::from_millis(200));
    let Err(error) = link.open(&machine("th-12", "TH-12", "harness-m-two")).await else {
        panic!("a new machine incarnation must not receive the old attach");
    };
    assert!(matches!(error, SandboxError::Timeout(_)));
    assert_eq!(registry.parked(), 1);
}

#[tokio::test]
async fn a_machine_without_a_thread_is_an_invalid_request() {
    let registry = RelayRegistry::new(1);
    let link = DialOutLink::new(registry, Duration::from_millis(50));
    let mut m = machine_a();
    m.launch.thread = None;
    assert!(matches!(
        link.open(&m).await,
        Err(SandboxError::InvalidRequest(_))
    ));
}

#[tokio::test]
async fn the_global_cap_refuses_with_resource_exhausted_and_a_malformed_identity_is_denied() {
    let registry = RelayRegistry::new(2);
    let _a = registry.attach(identity("th-1", "TH-1", "m-1")).unwrap();
    let _b = registry.attach(identity("th-2", "TH-2", "m-2")).unwrap();
    let full = registry
        .attach(identity("th-3", "TH-3", "m-3"))
        .err()
        .unwrap();
    assert!(matches!(full, RelayRefusal::Full));
    assert_eq!(
        tonic::Status::from(full).code(),
        tonic::Code::ResourceExhausted
    );
    // The same key replaces rather than counting twice.
    let _replacement = registry.attach(identity("th-1", "TH-1", "m-1")).unwrap();
    assert_eq!(registry.parked(), 2);
    let malformed = TunnelIdentity {
        sandbox_id: "UPPER".into(),
        thread_key: "TH-1".into(),
        machine_id: "m-1".into(),
    };
    let denied = registry.attach(malformed).err().unwrap();
    assert!(matches!(denied, RelayRefusal::InvalidIdentity));
    assert_eq!(
        tonic::Status::from(denied).code(),
        tonic::Code::PermissionDenied
    );
}

#[tokio::test]
async fn open_before_the_guest_dials_waits_and_succeeds_when_it_arrives() {
    let registry = RelayRegistry::new(2);
    let link = DialOutLink::new(registry.clone(), Duration::from_secs(10));
    let opening = tokio::spawn({
        let m = machine_a();
        async move { link.open(&m).await }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!opening.is_finished());
    let mut guest = registry
        .attach(identity("th-12", "TH-12", "harness-m-one"))
        .unwrap();
    let session = timeout(Duration::from_secs(5), opening)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    session.tx.send("x".into()).await.unwrap();
    assert_eq!(guest_text(&mut guest).await, "x\n");
}
