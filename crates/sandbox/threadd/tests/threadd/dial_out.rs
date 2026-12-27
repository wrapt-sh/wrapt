//! OS4c T5: the threadd dial-out client against a fake GuestRelay over loopback mTLS.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{net::SocketAddr, path::Path, time::Duration};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, UnixListener},
    sync::{mpsc, watch},
    time::timeout,
};
use tokio_stream::wrappers::{ReceiverStream, TcpListenerStream};
use tonic::{
    Request, Response, Status, Streaming,
    transport::{Certificate, Identity, Server, ServerTlsConfig},
};
use wrapt_threadd::{Settings, dial_out};
use wrapt_tunnel_api::{
    TunnelCa, TunnelIdentity,
    proto::{
        Chunk, chunk,
        guest_relay_server::{GuestRelay, GuestRelayServer},
    },
};

const DNS: &str = "relay.example";
const LIMIT: Duration = Duration::from_secs(20);

fn now() -> jiff::Timestamp {
    use wrapt_core::time::Clock;
    wrapt_core::time::SystemClock.now().as_jiff()
}

/// One attach as the fake relay sees it.
struct Attach {
    from_guest: Streaming<Chunk>,
    to_guest: mpsc::Sender<Result<Chunk, Status>>,
}

struct Fake {
    attaches: mpsc::Sender<Attach>,
}

#[tonic::async_trait]
impl GuestRelay for Fake {
    type AttachStream = ReceiverStream<Result<Chunk, Status>>;
    async fn attach(
        &self,
        request: Request<Streaming<Chunk>>,
    ) -> Result<Response<Self::AttachStream>, Status> {
        let (to_guest, rx) = mpsc::channel(8);
        self.attaches
            .send(Attach {
                from_guest: request.into_inner(),
                to_guest,
            })
            .await
            .map_err(|_| Status::unavailable("test over"))?;
        Ok(Response::new(ReceiverStream::new(rx)))
    }
}

struct Rig {
    ca: TunnelCa,
    addr: SocketAddr,
    attaches: mpsc::Receiver<Attach>,
    dir: tempfile::TempDir,
    stop: watch::Sender<bool>,
}

impl Rig {
    async fn start() -> Self {
        let ca = TunnelCa::generate(now()).unwrap();
        let server = ca
            .issue_server(DNS, now(), Duration::from_secs(3600))
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, attaches) = mpsc::channel(8);
        tokio::spawn(
            Server::builder()
                .tls_config(
                    ServerTlsConfig::new()
                        .identity(Identity::from_pem(server.cert_pem, server.key_pem))
                        .client_ca_root(Certificate::from_pem(ca.cert_pem()))
                        .client_auth_optional(false),
                )
                .unwrap()
                .add_service(GuestRelayServer::new(Fake { attaches: tx }))
                .serve_with_incoming(TcpListenerStream::new(listener)),
        );
        let dir = tempfile::Builder::new()
            .prefix("do")
            .tempdir_in("/tmp")
            .unwrap();
        std::fs::create_dir(dir.path().join("tunnel")).unwrap();
        std::fs::create_dir(dir.path().join("run")).unwrap();
        let (stop, _) = watch::channel(false);
        Self {
            ca,
            addr,
            attaches,
            dir,
            stop,
        }
    }

    fn cert_dir(&self) -> std::path::PathBuf {
        self.dir.path().join("tunnel")
    }

    fn run_dir(&self) -> std::path::PathBuf {
        self.dir.path().join("run")
    }

    fn write_certs(&self) {
        let who = TunnelIdentity::new("sb-one", "TH-1", "harness-m-one").unwrap();
        let issued = self.ca.issue_client(&who, now()).unwrap();
        let dir = self.cert_dir();
        std::fs::write(dir.join("ca.pem"), self.ca.cert_pem()).unwrap();
        std::fs::write(dir.join("cert.pem"), issued.cert_pem).unwrap();
        std::fs::write(dir.join("key.pem"), issued.key_pem).unwrap();
    }

    fn write_relay_json(&self) {
        std::fs::write(
            self.cert_dir().join("relay.json"),
            serde_json::json!({"relay_addr": self.addr.to_string(), "relay_server_name": DNS})
                .to_string(),
        )
        .unwrap();
    }

    fn settings(&self, dial_out: bool) -> Settings {
        Settings {
            cert_dir: self.cert_dir(),
            run_dir: self.run_dir(),
            dial_out,
            ..Settings::default()
        }
    }

    fn spawn(&self, dial_out: bool) -> tokio::task::JoinHandle<()> {
        dial_out::spawn(self.settings(dial_out), self.stop.subscribe())
    }

    async fn shutdown(self, task: tokio::task::JoinHandle<()>) {
        let _ = self.stop.send(true);
        timeout(LIMIT, task)
            .await
            .expect("stops on the stop signal")
            .unwrap();
    }
}

/// A fake control socket: sends `hello` on every connection and forwards what it reads.
fn control_socket(path: &Path) -> mpsc::Receiver<Vec<u8>> {
    let listener = UnixListener::bind(path).unwrap();
    let (tx, rx) = mpsc::channel(16);
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let tx = tx.clone();
            tokio::spawn(async move {
                if stream.write_all(b"{\"hello\":1}\n").await.is_err() {
                    return;
                }
                let mut buffer = vec![0_u8; 4096];
                while let Ok(n) = stream.read(&mut buffer).await {
                    if n == 0 || tx.send(buffer[..n].to_vec()).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    rx
}

async fn next_data(attach: &mut Attach) -> Vec<u8> {
    loop {
        let item = timeout(LIMIT, attach.from_guest.message())
            .await
            .expect("data in time")
            .unwrap()
            .expect("stream open");
        if let Some(chunk::Msg::Data(bytes)) = item.msg {
            return bytes;
        }
    }
}

async fn attach(rig: &mut Rig) -> Attach {
    timeout(LIMIT, rig.attaches.recv())
        .await
        .expect("a guest attaches in time")
        .expect("relay alive")
}

#[tokio::test]
async fn hello_reaches_the_relay_and_relay_bytes_reach_the_control_socket() {
    let mut rig = Rig::start().await;
    rig.write_certs();
    rig.write_relay_json();
    let mut from_control = control_socket(&rig.run_dir().join("control.sock"));
    let task = rig.spawn(true);
    let mut session = attach(&mut rig).await;
    let hello = next_data(&mut session).await;
    assert_eq!(hello, b"{\"hello\":1}\n");
    session
        .to_guest
        .send(Ok(Chunk {
            msg: Some(chunk::Msg::Data(b"{\"op\":\"x\"}\n".to_vec())),
        }))
        .await
        .unwrap();
    let got = timeout(LIMIT, from_control.recv()).await.unwrap().unwrap();
    assert_eq!(got, b"{\"op\":\"x\"}\n");
    rig.shutdown(task).await;
}

#[tokio::test]
async fn redials_after_the_server_drops_the_stream() {
    let mut rig = Rig::start().await;
    rig.write_certs();
    rig.write_relay_json();
    let _from_control = control_socket(&rig.run_dir().join("control.sock"));
    let task = rig.spawn(true);
    let mut first = attach(&mut rig).await;
    assert_eq!(next_data(&mut first).await, b"{\"hello\":1}\n");
    drop(first);
    let mut second = attach(&mut rig).await;
    assert_eq!(next_data(&mut second).await, b"{\"hello\":1}\n");
    rig.shutdown(task).await;
}

#[tokio::test]
async fn waits_for_relay_json_and_certificates_then_connects() {
    let mut rig = Rig::start().await;
    let mut from_control = control_socket(&rig.run_dir().join("control.sock"));
    let task = rig.spawn(true);
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(!task.is_finished(), "waits without exiting or panicking");
    assert!(rig.attaches.try_recv().is_err());
    rig.write_relay_json();
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(rig.attaches.try_recv().is_err(), "no certificate yet");
    rig.write_certs();
    let mut session = attach(&mut rig).await;
    assert_eq!(next_data(&mut session).await, b"{\"hello\":1}\n");
    drop(session);
    assert!(
        timeout(Duration::from_millis(100), from_control.recv())
            .await
            .is_err()
    );
    rig.shutdown(task).await;
}

#[tokio::test]
async fn nothing_connects_when_dial_out_is_off() {
    let mut rig = Rig::start().await;
    rig.write_certs();
    rig.write_relay_json();
    let _from_control = control_socket(&rig.run_dir().join("control.sock"));
    let task = rig.spawn(false);
    assert!(
        timeout(Duration::from_millis(1500), rig.attaches.recv())
            .await
            .is_err(),
        "off means no dial"
    );
    rig.shutdown(task).await;
}
