#![allow(clippy::unwrap_used)]
use crate::common;

use bytes::Bytes;
use common::*;
use std::time::Duration;
use tokio_stream::wrappers::ReceiverStream;
use wrapt_gateway::tunnel::{OpenError, StreamError, Timings};
use wrapt_tunnel_api::{
    TunnelCa, TunnelIdentity,
    proto::{self, Chunk, StreamKind, chunk, control_msg},
};

fn rotating_timings() -> Timings {
    Timings {
        server_cert_validity: Duration::from_secs(6),
        server_cert_renew_after: Duration::from_secs(4),
        ..Timings::default()
    }
}

// Inspect the certificate from a real, CA-verified TLS handshake without adding a parser
// dependency. The serial is the INTEGER following the explicit version in TBSCertificate.
async fn served_serial(f: &Fixture) -> Result<Vec<u8>, std::io::Error> {
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, pem::PemObject};
    let address = f.running.tunnel_addr;
    let cert =
        f.ca.issue_client(&identity(), wrapt_gateway::now())
            .unwrap();
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(CertificateDer::from_pem_slice(f.ca.cert_pem().as_bytes()).unwrap())
        .unwrap();
    let mut config = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_client_auth_cert(
            vec![CertificateDer::from_pem_slice(cert.cert_pem.as_bytes()).unwrap()],
            PrivateKeyDer::from_pem_slice(cert.key_pem.as_bytes()).unwrap(),
        )
        .unwrap();
    config.alpn_protocols = vec![b"h2".to_vec()];
    tokio::task::spawn_blocking(move || {
        let mut socket = std::net::TcpStream::connect_timeout(&address, Duration::from_secs(20))?;
        socket.set_read_timeout(Some(Duration::from_secs(20)))?;
        socket.set_write_timeout(Some(Duration::from_secs(20)))?;
        let mut connection = rustls::ClientConnection::new(
            std::sync::Arc::new(config),
            ServerName::try_from("tunnel.sb.wrapt.example").unwrap(),
        )
        .unwrap();
        while connection.is_handshaking() {
            connection.complete_io(&mut socket)?;
        }
        let certificates = connection.peer_certificates().unwrap();
        let mut certificate = certificates[0].as_ref();
        let mut tbs = der_value(&mut certificate, 0x30);
        let mut fields = der_value(&mut tbs, 0x30);
        let _version = der_value(&mut fields, 0xa0);
        Ok(der_value(&mut fields, 0x02).to_vec())
    })
    .await
    .unwrap()
}

fn der_value<'a>(input: &mut &'a [u8], tag: u8) -> &'a [u8] {
    assert_eq!(input[0], tag);
    let mut length = usize::from(input[1]);
    let mut offset = 2;
    if length & 0x80 != 0 {
        let bytes = length & 0x7f;
        length = 0;
        for byte in &input[offset..offset + bytes] {
            length = (length << 8) | usize::from(*byte);
        }
        offset += bytes;
    }
    let value = &input[offset..offset + length];
    *input = &input[offset + length..];
    value
}

#[tokio::test]
async fn server_identity_accepts_new_tunnels_after_original_expiry() {
    let f = Fixture::with_timings(rotating_timings()).await;
    let mut original = f.connect().await;
    f.count(1).await;
    // X.509 validity has second precision; leave a full second past the first expiry (6 s). Not
    // 8 s: that is the moment of the second renewal, when a new connection may meet the
    // generation that retires.
    tokio::time::sleep(Duration::from_millis(7500)).await;
    let cert =
        f.ca.issue_client(&identity(), wrapt_gateway::now())
            .unwrap();
    let client = f.client_with(Some(&cert)).await;
    assert!(
        client.is_ok(),
        "new TLS handshake failed after original server certificate expired: {client:?}"
    );
    let _replacement = Peer::connect(client.unwrap(), &identity(), true).await;
    f.count(1).await;
    tokio::time::timeout(Duration::from_secs(30), async {
        while let Ok(Some(_)) = original.incoming.message().await {}
    })
    .await
    .unwrap();
    f.running.shutdown().await;
}

#[tokio::test]
async fn server_identity_rotates_and_existing_tunnel_stream_survives() {
    let f = Fixture::with_timings(rotating_timings()).await;
    let serial = served_serial(&f).await.unwrap();
    let mut peer = f.connect().await;
    let mut stream = f
        .running
        .registry
        .open_stream("th-1", "machine-1", StreamKind::Ssh, None)
        .await
        .unwrap();
    let control_msg::Msg::OpenStream(open) = peer.next().await else {
        panic!("open required");
    };
    let (tx, mut incoming) = peer.data(open.stream_id, StreamKind::Ssh).await;
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if served_serial(&f).await.is_ok_and(|fresh| fresh != serial) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("server certificate serial never changed across rotation");
    assert!(
        stream.exit_code().is_none(),
        "rotation ended the existing tunnel"
    );
    stream
        .sender
        .send(Bytes::from_static(b"after rotation"))
        .await
        .unwrap();
    assert_eq!(
        incoming.message().await.unwrap().unwrap().msg,
        Some(chunk::Msg::Data(b"after rotation".to_vec()))
    );
    tx.send(Chunk {
        msg: Some(chunk::Msg::Data(b"still connected".to_vec())),
    })
    .await
    .unwrap();
    assert_eq!(
        stream.receiver.recv().await.unwrap().unwrap(),
        b"still connected"[..]
    );
    drop((tx, incoming, stream, peer));
    f.running.shutdown().await;
}

#[tokio::test]
async fn mtls_refuses_missing_foreign_and_expired_client_certificates() {
    let f = Fixture::new().await;
    let foreign = TunnelCa::generate(wrapt_gateway::now())
        .unwrap()
        .issue_client(&identity(), wrapt_gateway::now())
        .unwrap();
    let expired =
        f.ca.issue_client(
            &identity(),
            wrapt_gateway::now()
                .checked_sub(Duration::from_secs(2 * 86400))
                .unwrap(),
        )
        .unwrap();
    for cert in [None, Some(&foreign), Some(&expired)] {
        if let Ok(mut client) = f.client_with(cert).await {
            let result = client
                .control(tokio_stream::iter([proto::ControlMsg {
                    msg: Some(control_msg::Msg::Hello(proto::Hello::default())),
                }]))
                .await;
            if let Ok(response) = result {
                assert!(response.into_inner().message().await.is_err());
            }
        }
    }
    assert!(f.core.requests("/tunnels").is_empty());
    f.running.shutdown().await;
}

#[tokio::test]
async fn hello_mismatch_is_closed_without_calling_core() {
    let f = Fixture::new().await;
    let mismatched = TunnelIdentity::new("th-2", "TH-2", "machine-2").unwrap();
    let mut peer = Peer::connect(f.client(&identity()).await, &mismatched, false).await;
    assert!(matches!(peer.next().await, control_msg::Msg::Error(e) if e.code=="identity_mismatch"));
    assert!(peer.incoming.message().await.unwrap().is_none());
    assert!(f.core.requests("/tunnels").is_empty());
    f.count(0).await;
    f.running.shutdown().await;
}

#[tokio::test]
async fn first_control_message_must_be_hello() {
    let f = Fixture::new().await;
    let mut client = f.client(&identity()).await;
    let response = client
        .control(tokio_stream::iter([proto::ControlMsg {
            msg: Some(control_msg::Msg::Heartbeat(proto::Heartbeat { seq: 1 })),
        }]))
        .await
        .unwrap();
    let msg = response.into_inner().message().await.unwrap().unwrap();
    assert!(matches!(msg.msg, Some(control_msg::Msg::Error(_))));
    assert!(f.core.requests("/tunnels").is_empty());
    f.running.shutdown().await;
}

#[tokio::test]
async fn core_409_404_and_not_current_refuse_registration() {
    let f = Fixture::new().await;
    for status in [409, 404] {
        f.core.status("/api/internal/console/tunnels", status);
        let mut peer = f.connect().await;
        assert!(matches!(peer.next().await, control_msg::Msg::Error(_)));
        f.count(0).await;
    }
    f.core.state.overrides.lock().unwrap().insert(
        "/api/internal/console/tunnels".into(),
        (
            200,
            serde_json::json!({"thread_id":uuid::Uuid::now_v7(),"current":false}),
        ),
    );
    let mut peer = f.connect().await;
    assert!(matches!(peer.next().await, control_msg::Msg::Error(_)));
    f.count(0).await;
    f.running.shutdown().await;
}

#[tokio::test]
async fn validated_registration_health_and_replacement_close_old_tunnel() {
    let f = Fixture::new().await;
    let mut old = f.connect().await;
    f.count(1).await;
    let health: serde_json::Value =
        reqwest::get(format!("http://{}/healthz", f.running.public_addr))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
    assert_eq!(health, serde_json::json!({"status":"ok","tunnels":1}));
    let mut stream = f
        .running
        .registry
        .open_stream("th-1", "machine-1", StreamKind::Ssh, None)
        .await
        .unwrap();
    let _new = f.connect().await;
    f.count(1).await;
    poll(|| stream.exit_code().is_some()).await;
    assert_eq!(
        stream.receiver.recv().await.unwrap_err(),
        StreamError::TunnelClosed
    );
    let ended = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            match old.incoming.message().await {
                Ok(Some(_)) => {}
                _ => return true,
            }
        }
    })
    .await
    .unwrap();
    assert!(ended);
    f.running.shutdown().await;
}

#[tokio::test]
async fn resumed_machine_fences_registration_renewal_and_existing_tunnel() {
    let f = Fixture::with_timings(fast_timings()).await;
    let mut old = f.connect().await;
    f.count(1).await;
    f.core
        .state
        .machines
        .lock()
        .unwrap()
        .insert("th-1".into(), "machine-new".into());
    old.send(control_msg::Msg::RenewCert(proto::RenewCert {}))
        .await;
    assert!(matches!(old.next().await, control_msg::Msg::Error(_)));
    f.count(0).await;
    let mut stale = f.connect().await;
    assert!(matches!(stale.next().await, control_msg::Msg::Error(_)));
    f.count(0).await;
    f.core
        .state
        .machines
        .lock()
        .unwrap()
        .insert("th-1".into(), "machine-1".into());
    let _old = f.connect().await;
    f.count(1).await;
    f.core
        .state
        .machines
        .lock()
        .unwrap()
        .insert("th-1".into(), "machine-new".into());
    f.count(0).await;
    f.running.shutdown().await;
}

#[tokio::test]
async fn failed_revalidation_expires_last_good_authorization() {
    let f = Fixture::with_timings(fast_timings()).await;
    let _peer = f.connect().await;
    f.count(1).await;
    f.core.down();
    f.count(0).await;
    f.running.shutdown().await;
}

#[tokio::test]
async fn renewal_issues_exact_identity_and_trusted_certificate() {
    let f = Fixture::new().await;
    let mut peer = f.connect().await;
    peer.send(control_msg::Msg::RenewCert(proto::RenewCert {}))
        .await;
    let control_msg::Msg::CertIssued(issued) = peer.next().await else {
        panic!("expected renewed certificate");
    };
    use base64::Engine;
    let der = base64::engine::general_purpose::STANDARD
        .decode(
            issued
                .cert_pem
                .lines()
                .filter(|l| !l.starts_with('-'))
                .collect::<String>(),
        )
        .unwrap();
    assert_eq!(
        wrapt_tunnel_api::identity_from_cert_der(&der).unwrap(),
        identity()
    );
    let cert = wrapt_tunnel_api::IssuedCert {
        cert_pem: issued.cert_pem,
        key_pem: issued.key_pem,
        not_before: wrapt_gateway::now(),
        not_after: wrapt_gateway::now(),
    };
    let _renewed = Peer::connect(
        f.client_with(Some(&cert)).await.unwrap(),
        &identity(),
        false,
    )
    .await;
    f.count(1).await;
    f.running.shutdown().await;
}

#[tokio::test]
async fn gateway_heartbeats_and_three_missed_client_heartbeats_close() {
    let f = Fixture::with_timings(Timings {
        authorization_validity: Duration::from_secs(300),
        ..Timings::default()
    })
    .await;
    let mut peer = Peer::connect(f.client(&identity()).await, &identity(), false).await;
    tokio::task::yield_now().await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(15)).await;
    tokio::time::resume();
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(20), peer.incoming.message())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .msg,
        Some(control_msg::Msg::Heartbeat(_))
    ));
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(31)).await;
    tokio::time::resume();
    assert!(matches!(peer.next().await,control_msg::Msg::Error(e) if e.code=="heartbeat_timeout"));
    f.count(0).await;
    f.running.shutdown().await;
}

#[tokio::test]
async fn stream_bytes_controls_exit_and_machine_routing() {
    let f = Fixture::new().await;
    let mut peer = f.connect().await;
    assert!(matches!(
        f.running
            .registry
            .open_stream("unknown", "machine-1", StreamKind::Ssh, None)
            .await,
        Err(OpenError::NoTunnel)
    ));
    assert!(matches!(
        f.running
            .registry
            .open_stream("th-1", "other", StreamKind::Ssh, None)
            .await,
        Err(OpenError::StaleMachine)
    ));
    let mut stream = f
        .running
        .registry
        .open_stream(
            "th-1",
            "machine-1",
            StreamKind::Pty,
            Some(proto::open_stream::Params::Pty(proto::PtyParams {
                window: "shell".into(),
                read_only: false,
                cols: 80,
                rows: 24,
                viewer: "@maya".into(),
            })),
        )
        .await
        .unwrap();
    let control_msg::Msg::OpenStream(open) = peer.next().await else {
        panic!("open");
    };
    assert!(open.stream_id < 1 << 63);
    let (tx, mut rx) = peer.data(open.stream_id, StreamKind::Pty).await;
    stream
        .sender
        .send(Bytes::from_static(b"input"))
        .await
        .unwrap();
    assert_eq!(
        rx.message().await.unwrap().unwrap().msg,
        Some(chunk::Msg::Data(b"input".to_vec()))
    );
    tx.send(Chunk {
        msg: Some(chunk::Msg::Data(b"output".to_vec())),
    })
    .await
    .unwrap();
    assert_eq!(
        stream.receiver.recv().await.unwrap().unwrap(),
        b"output"[..]
    );
    stream.resize(132, 40).unwrap();
    stream.select_window("agent").unwrap();
    assert!(
        matches!(peer.next().await,control_msg::Msg::Resize(p) if p.cols==132 && p.rows==40 && p.stream_id==open.stream_id)
    );
    assert!(matches!(peer.next().await,control_msg::Msg::SelectWindow(p) if p.name=="agent"));
    peer.send(control_msg::Msg::StreamExit(proto::StreamExit {
        stream_id: open.stream_id,
        code: 17,
    }))
    .await;
    assert_eq!(stream.wait_exit().await.unwrap(), 17);
    assert!(stream.receiver.recv().await.unwrap().is_none());
    f.running.shutdown().await;
}

#[tokio::test]
async fn data_end_reports_code_and_close_reaches_threadd() {
    let f = Fixture::new().await;
    let mut peer = f.connect().await;
    let stream = f
        .running
        .registry
        .open_stream("th-1", "machine-1", StreamKind::Ssh, None)
        .await
        .unwrap();
    let control_msg::Msg::OpenStream(open) = peer.next().await else {
        panic!("open");
    };
    let (tx, _rx) = peer.data(open.stream_id, StreamKind::Ssh).await;
    tx.send(Chunk {
        msg: Some(chunk::Msg::End(proto::End { code: 23 })),
    })
    .await
    .unwrap();
    assert_eq!(stream.wait_exit().await.unwrap(), 23);
    let stream = f
        .running
        .registry
        .open_stream("th-1", "machine-1", StreamKind::Ssh, None)
        .await
        .unwrap();
    let _ = peer.next().await;
    stream.close().unwrap();
    assert!(
        matches!(peer.next().await,control_msg::Msg::CloseStream(c) if c.stream_id==stream.id())
    );
    f.running.shutdown().await;
}

#[tokio::test]
async fn other_certificate_cannot_claim_pending_stream() {
    let f = Fixture::new().await;
    let mut peer = f.connect().await;
    let _stream = f
        .running
        .registry
        .open_stream("th-1", "machine-1", StreamKind::Ssh, None)
        .await
        .unwrap();
    let control_msg::Msg::OpenStream(open) = peer.next().await else {
        panic!("open");
    };
    let other_identity = TunnelIdentity::new("th-2", "TH-2", "machine-2").unwrap();
    let mut other = Peer::connect(f.client(&other_identity).await, &other_identity, true).await;
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    tx.send(Chunk {
        msg: Some(chunk::Msg::Open(proto::Open {
            stream_id: open.stream_id,
            kind: StreamKind::Ssh.into(),
            recording: None,
        })),
    })
    .await
    .unwrap();
    assert!(other.client.data(ReceiverStream::new(rx)).await.is_err());
    let _valid = peer.data(open.stream_id, StreamKind::Ssh).await;
    f.running.shutdown().await;
}

#[tokio::test]
async fn stalled_stream_does_not_block_another_stream_or_control() {
    let f = Fixture::new().await;
    let mut peer = f.connect().await;
    let mut stalled = f
        .running
        .registry
        .open_stream("th-1", "machine-1", StreamKind::Ssh, None)
        .await
        .unwrap();
    let control_msg::Msg::OpenStream(a) = peer.next().await else {
        panic!("open");
    };
    let (tx, _rx) = peer.data(a.stream_id, StreamKind::Ssh).await;
    let flood = tokio::spawn(async move {
        if tx
            .send(Chunk {
                msg: Some(chunk::Msg::Data(vec![42; 1024 * 1024])),
            })
            .await
            .is_err()
        {
            return;
        }
        for _ in 0..1024 {
            if tx
                .send(Chunk {
                    msg: Some(chunk::Msg::Data(vec![42; 16384])),
                })
                .await
                .is_err()
            {
                return;
            }
        }
    });
    // Confirm the large message is being forwarded, then stop consuming this stream. The
    // remaining message is larger than its bounded byte queue, so its reader must stall.
    assert!(stalled.receiver.recv().await.unwrap().is_some());
    let mut active = f
        .running
        .registry
        .open_stream("th-1", "machine-1", StreamKind::Ssh, None)
        .await
        .unwrap();
    let control_msg::Msg::OpenStream(b) = peer.next().await else {
        panic!("open");
    };
    let (tx, _rx) = peer.data(b.stream_id, StreamKind::Ssh).await;
    tx.send(Chunk {
        msg: Some(chunk::Msg::Data(b"still flowing".to_vec())),
    })
    .await
    .unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(20), active.receiver.recv())
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        b"still flowing"[..]
    );
    flood.abort();
    f.running.shutdown().await;
}

#[tokio::test]
async fn status_and_ports_notifications_and_forwarding_use_certificate_identity() {
    let f = Fixture::with_timings(fast_timings()).await;
    let peer = f.connect().await;
    let mut snapshot = f.running.registry.subscribe("th-1", "machine-1").unwrap();
    peer.send(control_msg::Msg::Status(proto::Status {
        windows: vec!["agent".into(), "shell".into()],
        driver: "console".into(),
        ..Default::default()
    }))
    .await;
    tokio::time::timeout(Duration::from_secs(20), snapshot.changed())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(snapshot.borrow().status.driver, "console");
    f.core.status("/api/internal/console/previews", 503);
    peer.send(control_msg::Msg::Ports(proto::Ports {
        ports: vec![proto::Port {
            port: 3000,
            process: "vite".into(),
        }],
    }))
    .await;
    poll(|| !f.core.requests("/previews").is_empty()).await;
    f.core
        .state
        .overrides
        .lock()
        .unwrap()
        .remove("/api/internal/console/previews");
    poll(|| f.core.requests("/previews").len() >= 2).await;
    let req = f.core.requests("/previews").pop().unwrap();
    assert_eq!(req.json["sandbox_id"], "th-1");
    assert_eq!(req.json["thread_key"], "TH-1");
    assert_eq!(req.json["machine_id"], "machine-1");
    assert_eq!(req.json["ports"][0]["port"], 3000);
    assert_eq!(
        f.running
            .registry
            .subscribe("th-1", "machine-1")
            .unwrap()
            .borrow()
            .ports
            .ports[0]
            .port,
        3000
    );
    f.running.shutdown().await;
}

#[tokio::test]
async fn ports_sent_immediately_after_hello_are_forwarded() {
    let f = Fixture::with_timings(fast_timings()).await;
    let mut client = f.client(&identity()).await;
    let (tx, rx) = tokio::sync::mpsc::channel(16);
    for message in [
        control_msg::Msg::Hello(proto::Hello {
            sandbox_id: "th-1".into(),
            thread_key: "TH-1".into(),
            machine_id: "machine-1".into(),
            version: "test".into(),
            boot_id: "test".into(),
        }),
        control_msg::Msg::Ports(proto::Ports {
            ports: vec![proto::Port {
                port: 3000,
                process: "vite".into(),
            }],
        }),
    ] {
        tx.send(proto::ControlMsg { msg: Some(message) })
            .await
            .unwrap();
    }
    let _response = client.control(ReceiverStream::new(rx)).await.unwrap();
    poll(|| !f.core.requests("/previews").is_empty()).await;
    drop(tx);
    f.running.shutdown().await;
}

#[tokio::test]
async fn invalid_new_tunnel_cannot_replace_registered_tunnel() {
    let f = Fixture::new().await;
    let _old = f.connect().await;
    f.count(1).await;
    f.core.status("/api/internal/console/tunnels", 409);
    let mut refused = f.connect().await;
    assert!(matches!(refused.next().await, control_msg::Msg::Error(_)));
    f.count(1).await;
    let stream = f
        .running
        .registry
        .open_stream("th-1", "machine-1", StreamKind::Ssh, None)
        .await
        .unwrap();
    assert!(stream.exit_code().is_none());
    f.running.shutdown().await;
}

#[tokio::test]
async fn hanging_core_revalidation_still_closes_at_45_second_authorization_deadline() {
    let f = Fixture::with_timings(Timings {
        heartbeat_interval: Duration::from_secs(60),
        ..Timings::default()
    })
    .await;
    let mut peer = f.connect().await;
    f.count(1).await;
    f.core
        .state
        .hangs
        .lock()
        .unwrap()
        .insert("/api/internal/console/tunnels".into());
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(20)).await;
    tokio::time::resume();
    poll(|| f.core.requests("/tunnels").len() >= 2).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(26)).await;
    tokio::time::resume();
    assert!(matches!(peer.next().await,control_msg::Msg::Error(e) if e.code=="unavailable"));
    f.count(0).await;
    f.running.shutdown().await;
}

#[tokio::test]
async fn dropping_last_stream_handles_closes_remote_stream() {
    let f = Fixture::new().await;
    let mut peer = f.connect().await;
    let stream = f
        .running
        .registry
        .open_stream("th-1", "machine-1", StreamKind::Ssh, None)
        .await
        .unwrap();
    let control_msg::Msg::OpenStream(open) = peer.next().await else {
        panic!("open required");
    };
    drop(stream);
    assert!(
        matches!(peer.next().await,control_msg::Msg::CloseStream(c) if c.stream_id==open.stream_id)
    );
    f.running.shutdown().await;
}

#[tokio::test]
async fn delayed_old_validation_cannot_replace_new_machine() {
    let f = Fixture::new().await;
    let gate = std::sync::Arc::new(tokio::sync::Notify::new());
    f.core
        .state
        .tunnel_reply_gates
        .lock()
        .unwrap()
        .insert("machine-1".into(), gate.clone());
    let old_client = f.client(&identity()).await;
    let old = tokio::spawn(async move { Peer::connect(old_client, &identity(), true).await });
    poll(|| f.core.requests("/tunnels").len() == 1).await;
    f.core
        .state
        .machines
        .lock()
        .unwrap()
        .insert("th-1".into(), "machine-new".into());
    let new_identity = TunnelIdentity::new("th-1", "TH-1", "machine-new").unwrap();
    let new_client = f.client(&new_identity).await;
    let new = tokio::spawn(async move { Peer::connect(new_client, &new_identity, true).await });
    // Without serialization the newer validation completes first. With serialization it
    // proceeds when the old core request times out; either way use a generous request bound.
    poll(|| f.core.requests("/tunnels").len() >= 2).await;
    let _new = tokio::time::timeout(Duration::from_secs(20), new)
        .await
        .unwrap()
        .unwrap();
    gate.notify_one();
    let _old = tokio::time::timeout(Duration::from_secs(20), old)
        .await
        .unwrap()
        .unwrap();
    assert!(f.running.registry.subscribe("th-1", "machine-new").is_ok());
    assert!(matches!(
        f.running
            .registry
            .open_stream("th-1", "machine-1", StreamKind::Ssh, None)
            .await,
        Err(OpenError::StaleMachine)
    ));
    f.running.shutdown().await;
}
