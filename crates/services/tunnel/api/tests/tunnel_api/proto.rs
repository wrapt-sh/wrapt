#![allow(clippy::unwrap_used)]

use prost::Message;
use wrapt_tunnel_api::proto::{self as p, chunk, control_msg, open_stream};

fn roundtrip<M: Message + Default + PartialEq + std::fmt::Debug>(message: &M) {
    assert_eq!(
        &M::decode(message.encode_to_vec().as_slice()).unwrap(),
        message
    );
}

#[test]
fn every_control_message_prost_roundtrip() {
    use control_msg::Msg;
    let messages = vec![
        Msg::Hello(p::Hello {
            sandbox_id: "th-1".into(),
            thread_key: "TH-1".into(),
            machine_id: "machine-1".into(),
            version: "0.1.0".into(),
            boot_id: "boot-1".into(),
        }),
        Msg::Heartbeat(p::Heartbeat { seq: u64::MAX }),
        Msg::OpenStream(p::OpenStream {
            stream_id: u64::MAX,
            kind: p::StreamKind::Pty.into(),
            params: Some(open_stream::Params::Pty(p::PtyParams {
                window: "shell".into(),
                read_only: true,
                cols: 132,
                rows: 40,
                viewer: "@mo".into(),
            })),
        }),
        Msg::OpenStream(p::OpenStream {
            stream_id: 2,
            kind: p::StreamKind::Tcp.into(),
            params: Some(open_stream::Params::Tcp(p::TcpParams { port: 3000 })),
        }),
        Msg::CloseStream(p::CloseStream { stream_id: 1 }),
        Msg::Resize(p::Resize {
            stream_id: 1,
            cols: 80,
            rows: 24,
        }),
        Msg::SelectWindow(p::SelectWindow {
            stream_id: 1,
            name: "agent".into(),
        }),
        Msg::StreamExit(p::StreamExit {
            stream_id: 1,
            code: -1,
        }),
        Msg::Status(p::Status {
            windows: vec!["agent".into(), "shell".into()],
            driver: "console".into(),
            tabs: true,
            setup: "failed".into(),
        }),
        Msg::OpenWindow(p::OpenWindow { stream_id: 3 }),
        Msg::CloseWindow(p::CloseWindow {
            stream_id: 3,
            name: "shell-2".into(),
        }),
        Msg::Selected(p::Selected {
            stream_id: 3,
            window: "shell-2".into(),
        }),
        Msg::Ports(p::Ports {
            ports: vec![p::Port {
                port: 3000,
                process: "node".into(),
            }],
        }),
        Msg::RecordingAck(p::RecordingAck {
            recording_id: "recording-1".into(),
            seq: 1,
            ok: false,
            retry: true,
        }),
        Msg::RenewCert(p::RenewCert {}),
        Msg::CertIssued(p::CertIssued {
            cert_pem: "certificate".into(),
            key_pem: "key".into(),
            not_after_unix: 1_800_000_000,
        }),
        Msg::Error(p::Error {
            code: "forbidden".into(),
            message: "machine retired".into(),
        }),
    ];
    for msg in messages {
        roundtrip(&p::ControlMsg { msg: Some(msg) });
    }
}

/// An older threadd sends a Status without `tabs` and `setup`: it decodes with both empty. An
/// older peer skips the new control messages (unknown oneof fields) instead of failing.
#[test]
fn window_tabs_are_backward_compatible_on_the_wire() {
    #[derive(Clone, PartialEq, Message)]
    struct OldStatus {
        #[prost(string, repeated, tag = "1")]
        windows: Vec<String>,
        #[prost(string, tag = "2")]
        driver: String,
    }
    let old = OldStatus {
        windows: vec!["agent".into(), "shell".into(), "setup".into()],
        driver: "chat".into(),
    };
    let new = p::Status::decode(old.encode_to_vec().as_slice()).unwrap();
    assert_eq!(new.windows, old.windows);
    assert!(!new.tabs);
    assert_eq!(new.setup, "");
    #[derive(Clone, PartialEq, Message)]
    struct OldControl {
        #[prost(message, optional, tag = "2")]
        heartbeat: Option<p::Heartbeat>,
    }
    for msg in [
        control_msg::Msg::OpenWindow(p::OpenWindow { stream_id: 1 }),
        control_msg::Msg::CloseWindow(p::CloseWindow {
            stream_id: 1,
            name: "shell".into(),
        }),
        control_msg::Msg::Selected(p::Selected {
            stream_id: 1,
            window: "agent".into(),
        }),
    ] {
        let bytes = p::ControlMsg { msg: Some(msg) }.encode_to_vec();
        assert_eq!(
            OldControl::decode(bytes.as_slice()).unwrap().heartbeat,
            None
        );
    }
}

#[test]
fn every_data_chunk_and_stream_kind_prost_roundtrip() {
    for kind in [
        p::StreamKind::Unspecified,
        p::StreamKind::Pty,
        p::StreamKind::Ssh,
        p::StreamKind::Tcp,
        p::StreamKind::Recording,
        p::StreamKind::Events,
    ] {
        roundtrip(&p::Chunk {
            msg: Some(chunk::Msg::Open(p::Open {
                stream_id: u64::MAX,
                kind: kind.into(),
                recording: Some(p::RecordingMeta {
                    recording_id: "recording-1".into(),
                    thread_key: "TH-1".into(),
                    window: "shell".into(),
                    pane: "%1".into(),
                    seq: 1,
                    started_at_unix_ms: 1_793_016_000_000,
                    ended_at_unix_ms: 1_793_016_060_000,
                    sha256: vec![0xab; 32],
                    width: 132,
                    height: 40,
                }),
            })),
        });
    }
    roundtrip(&p::Chunk {
        msg: Some(chunk::Msg::Data(vec![0, 255, 1, 2])),
    });
    roundtrip(&p::Chunk {
        msg: Some(chunk::Msg::End(p::End { code: -1 })),
    });
    assert_eq!(p::StreamKind::Events as i32, 5);
}

#[test]
fn generated_client_and_server_are_available() {
    fn client<T>(_: Option<p::tunnel_client::TunnelClient<T>>) {}
    client::<tonic::transport::Channel>(None);
    // This path only exists when tonic-prost-build generated the server as well.
    fn server<T: p::tunnel_server::Tunnel>() {}
    let _ = server::<NeverServed>;
}

struct NeverServed;

#[tonic::async_trait]
impl p::tunnel_server::Tunnel for NeverServed {
    type ControlStream = tonic::Streaming<p::ControlMsg>;
    type DataStream = tonic::Streaming<p::Chunk>;

    async fn control(
        &self,
        _: tonic::Request<tonic::Streaming<p::ControlMsg>>,
    ) -> Result<tonic::Response<Self::ControlStream>, tonic::Status> {
        Err(tonic::Status::unimplemented("contract test"))
    }
    async fn data(
        &self,
        _: tonic::Request<tonic::Streaming<p::Chunk>>,
    ) -> Result<tonic::Response<Self::DataStream>, tonic::Status> {
        Err(tonic::Status::unimplemented("contract test"))
    }
}
