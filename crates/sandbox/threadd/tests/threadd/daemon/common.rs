use std::pin::Pin;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use futures_util::Stream;
use tokio::sync::{mpsc, watch};
use tokio_stream::wrappers::{ReceiverStream, TcpListenerStream};
use tonic::transport::{Certificate, Identity, Server};
use wrapt_threadd::{Running, Settings};
use wrapt_tunnel_api::proto::{
    self, Chunk, ControlMsg, chunk, control_msg,
    tunnel_server::{Tunnel, TunnelServer},
};
use wrapt_tunnel_api::{TunnelCa, TunnelIdentity};

pub const LIMIT: Duration = Duration::from_secs(20);
pub const DNS: &str = "tunnel.sb.wrapt.example";

pub fn clock_now() -> jiff::Timestamp {
    use wrapt_core::time::Clock;
    wrapt_core::time::SystemClock.now().as_jiff()
}

pub fn tmux_available() -> bool {
    if Command::new("tmux")
        .arg("-V")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        return true;
    }
    assert!(
        std::env::var_os("CI").is_none(),
        "CI must install tmux (D17)"
    );
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "SKIP: tmux is not on PATH");
    false
}

pub struct Socket {
    pub dir: tempfile::TempDir,
    pub path: std::path::PathBuf,
}

impl Socket {
    pub fn new() -> Self {
        let dir = tempfile::Builder::new()
            .prefix("th")
            .tempdir_in("/tmp")
            .unwrap();
        let path = dir.path().join("t");
        assert!(path.as_os_str().len() < 104);
        Self { dir, path }
    }

    pub fn command(&self, args: &[&str]) -> String {
        let out = Command::new("tmux")
            .args(["-f", "/dev/null", "-S"])
            .arg(&self.path)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "tmux {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim_end().to_owned()
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        let _ = Command::new("tmux")
            .arg("-S")
            .arg(&self.path)
            .arg("kill-server")
            .output();
    }
}

pub struct Control {
    pub tx: mpsc::Sender<Result<ControlMsg, tonic::Status>>,
    pub rx: mpsc::Receiver<ControlMsg>,
    pub peer: Vec<u8>,
}

impl Control {
    pub async fn send(&self, msg: control_msg::Msg) {
        self.tx
            .send(Ok(ControlMsg { msg: Some(msg) }))
            .await
            .unwrap();
    }

    pub async fn next(
        &mut self,
        predicate: impl Fn(&control_msg::Msg) -> bool,
    ) -> control_msg::Msg {
        tokio::time::timeout(LIMIT, async {
            loop {
                let msg = self.rx.recv().await.expect("control ended").msg.unwrap();
                if predicate(&msg) {
                    return msg;
                }
            }
        })
        .await
        .expect("control message timeout")
    }

    pub async fn status(&mut self, windows: &[&str]) {
        self.next(|msg| matches!(msg, control_msg::Msg::Status(s) if s.windows == windows))
            .await;
    }
}

pub struct Data {
    pub open: proto::Open,
    pub tx: mpsc::Sender<Result<Chunk, tonic::Status>>,
    pub rx: mpsc::Receiver<Chunk>,
}

impl Data {
    pub async fn send(&self, bytes: &[u8]) {
        self.tx
            .send(Ok(Chunk {
                msg: Some(chunk::Msg::Data(bytes.to_vec())),
            }))
            .await
            .unwrap();
    }

    pub async fn until(&mut self, needle: &str) -> Vec<u8> {
        tokio::time::timeout(LIMIT, async {
            let mut all = Vec::new();
            loop {
                let msg = self.rx.recv().await.expect("data ended").msg.unwrap();
                match msg {
                    chunk::Msg::Data(bytes) => all.extend(bytes),
                    chunk::Msg::End(end) => panic!("stream exited {} before {needle:?}", end.code),
                    chunk::Msg::Open(_) => panic!("second Open"),
                }
                if String::from_utf8_lossy(&all).contains(needle) {
                    return all;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("data timeout waiting for {needle:?}"))
    }

    pub async fn end(&mut self) -> i32 {
        tokio::time::timeout(LIMIT, async {
            while let Some(chunk) = self.rx.recv().await {
                if let Some(chunk::Msg::End(end)) = chunk.msg {
                    return end.code;
                }
            }
            panic!("data closed without End");
        })
        .await
        .unwrap()
    }
}

/// The sending half of the newest control stream. Weak, so a test that drops its `Control` still
/// ends the stream.
type LatestControl =
    Arc<std::sync::Mutex<Option<mpsc::WeakSender<Result<ControlMsg, tonic::Status>>>>>;

type ResponseStream<T> = Pin<Box<dyn Stream<Item = Result<T, tonic::Status>> + Send>>;

#[derive(Clone)]
struct Gateway {
    controls: mpsc::Sender<Control>,
    latest: LatestControl,
    data: mpsc::Sender<Data>,
}

#[tonic::async_trait]
impl Tunnel for Gateway {
    type ControlStream = ResponseStream<ControlMsg>;
    type DataStream = ResponseStream<Chunk>;

    async fn control(
        &self,
        request: tonic::Request<tonic::Streaming<ControlMsg>>,
    ) -> Result<tonic::Response<Self::ControlStream>, tonic::Status> {
        let peer = request.peer_certs().unwrap()[0].as_ref().to_vec();
        let mut incoming = request.into_inner();
        let (tx, response) = mpsc::channel(16);
        let (received, rx) = mpsc::channel(128);
        tokio::spawn(async move {
            while let Ok(Some(msg)) = incoming.message().await {
                if received.send(msg).await.is_err() {
                    break;
                }
            }
        });
        *self.latest.lock().unwrap() = Some(tx.downgrade());
        self.controls.send(Control { tx, rx, peer }).await.unwrap();
        Ok(tonic::Response::new(Box::pin(ReceiverStream::new(
            response,
        ))))
    }

    async fn data(
        &self,
        request: tonic::Request<tonic::Streaming<Chunk>>,
    ) -> Result<tonic::Response<Self::DataStream>, tonic::Status> {
        let mut incoming = request.into_inner();
        let first = incoming
            .message()
            .await?
            .ok_or_else(|| tonic::Status::invalid_argument("missing Open"))?;
        let Some(chunk::Msg::Open(open)) = first.msg else {
            return Err(tonic::Status::invalid_argument("first chunk is not Open"));
        };
        let (tx, response) = mpsc::channel(16);
        // This intentionally stops consuming HTTP/2 DATA after one buffered message when the
        // test stops reading, exercising per-stream flow control rather than a large fake queue.
        let (received, rx) = mpsc::channel(1);
        let completion = tx.clone();
        let acknowledge_end = open.kind != i32::from(proto::StreamKind::Recording);
        tokio::spawn(async move {
            while let Ok(Some(msg)) = incoming.message().await {
                let end = match &msg.msg {
                    Some(chunk::Msg::End(end)) if acknowledge_end => Some(*end),
                    _ => None,
                };
                if received.send(msg).await.is_err() {
                    break;
                }
                if let Some(end) = end {
                    let _ = completion
                        .send(Ok(Chunk {
                            msg: Some(chunk::Msg::End(end)),
                        }))
                        .await;
                    break;
                }
            }
        });
        self.data.send(Data { open, tx, rx }).await.unwrap();
        Ok(tonic::Response::new(Box::pin(ReceiverStream::new(
            response,
        ))))
    }
}

pub struct Stack {
    pub running: Option<Running>,
    pub socket: Socket,
    pub ca: TunnelCa,
    pub identity: TunnelIdentity,
    controls: mpsc::Receiver<Control>,
    latest: LatestControl,
    data: mpsc::Receiver<Data>,
    stop: watch::Sender<bool>,
    server: tokio::task::JoinHandle<()>,
    pub cert: wrapt_tunnel_api::IssuedCert,
}

impl Stack {
    pub async fn start(ssh_port: u16) -> Self {
        Self::issued_at(ssh_port, clock_now()).await
    }

    pub async fn issued_at(ssh_port: u16, issued_at: jiff::Timestamp) -> Self {
        Self::configured(ssh_port, issued_at, |_| {}).await
    }

    /// As `start`, letting the test adjust the daemon's settings (given the stack's directory).
    pub async fn start_with(
        ssh_port: u16,
        prepare: impl FnOnce(&std::path::Path, &mut Settings),
    ) -> Self {
        Self::configured(ssh_port, clock_now(), |(dir, settings)| {
            prepare(dir, settings);
        })
        .await
    }

    async fn configured(
        ssh_port: u16,
        issued_at: jiff::Timestamp,
        prepare: impl FnOnce((&std::path::Path, &mut Settings)),
    ) -> Self {
        let socket = Socket::new();
        let ca = TunnelCa::generate(clock_now()).unwrap();
        let identity = TunnelIdentity::new("th-27", "TH-27", "machine-fictional-1").unwrap();
        let cert = ca.issue_client(&identity, issued_at).unwrap();
        std::fs::write(socket.dir.path().join("ca.pem"), ca.cert_pem()).unwrap();
        std::fs::write(socket.dir.path().join("cert.pem"), &cert.cert_pem).unwrap();
        std::fs::write(socket.dir.path().join("key.pem"), &cert.key_pem).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (stop, _) = watch::channel(false);
        let ca_pem = ca.cert_pem();
        let server_cert = ca
            .issue_server(DNS, clock_now(), Duration::from_secs(3600))
            .unwrap();
        let (controls_tx, controls) = mpsc::channel(16);
        let (data_tx, data) = mpsc::channel(16);
        let latest = LatestControl::default();
        let gateway = Gateway {
            controls: controls_tx,
            latest: latest.clone(),
            data: data_tx,
        };
        let mut stopping = stop.subscribe();
        let server = tokio::spawn(async move {
            Server::builder()
                .tls_config(
                    tonic::transport::ServerTlsConfig::new()
                        .identity(Identity::from_pem(
                            server_cert.cert_pem,
                            server_cert.key_pem,
                        ))
                        .client_ca_root(Certificate::from_pem(ca_pem)),
                )
                .unwrap()
                .add_service(TunnelServer::new(gateway))
                .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async move {
                    let _ = stopping.changed().await;
                })
                .await
                .unwrap();
        });
        let mut settings = Settings {
            tunnel_addr: addr.to_string(),
            tunnel_server_name: Some(DNS.into()),
            cert_dir: socket.dir.path().to_owned(),
            tmux_socket: socket.path.clone(),
            workdir: socket.dir.path().to_owned(),
            ssh_port,
            tmux_user: None,
            run_dir: socket.dir.path().join("run"),
            ..Settings::default()
        };
        prepare((socket.dir.path(), &mut settings));
        let running = wrapt_threadd::start(settings).await.unwrap();
        Self {
            running: Some(running),
            socket,
            ca,
            identity,
            controls,
            latest,
            data,
            stop,
            server,
            cert,
        }
    }

    pub fn running(&self) -> &Running {
        self.running.as_ref().unwrap()
    }

    /// Adds a window to the thread's session as a person could over SSH (tmux starts with only
    /// `agent`; console tabs open through `OpenWindow`).
    pub fn add_window(&self, name: &str) {
        let dir = self.socket.dir.path().to_str().unwrap().to_owned();
        self.socket
            .command(&["new-window", "-d", "-t", "=th-27:", "-n", name, "-c", &dir]);
    }

    pub async fn control(&mut self) -> Control {
        tokio::time::timeout(LIMIT, self.controls.recv())
            .await
            .unwrap()
            .unwrap()
    }

    pub async fn data(&mut self, id: u64) -> Data {
        let data = self.next_data().await;
        assert_eq!(data.open.stream_id, id);
        data
    }

    pub async fn next_data(&mut self) -> Data {
        tokio::time::timeout(LIMIT, self.data.recv())
            .await
            .unwrap()
            .unwrap()
    }

    pub async fn ready(&mut self) -> Control {
        let mut control = self.control().await;
        let hello = control
            .next(|m| matches!(m, control_msg::Msg::Hello(_)))
            .await;
        let control_msg::Msg::Hello(hello) = hello else {
            unreachable!()
        };
        assert_eq!(hello.sandbox_id, self.identity.sandbox_id);
        assert_eq!(hello.thread_key, self.identity.thread_key);
        assert_eq!(hello.machine_id, self.identity.machine_id);
        assert_eq!(hello.version, env!("CARGO_PKG_VERSION"));
        assert!(uuid::Uuid::parse_str(&hello.boot_id).is_ok());
        control
            .send(control_msg::Msg::Heartbeat(proto::Heartbeat { seq: 1 }))
            .await;
        // The client receives the Control response after we receive Hello. Recorder
        // calls require that response before they can open a Data stream.
        poll("tunnel connected", || self.running().tunnel.is_connected()).await;
        control
    }

    /// Stops the daemon. The gateway confirms every recording that is still pending, as the real
    /// one does once it has stored it; without that the daemon waits ten seconds for it
    /// (`recording::shutdown_gives_up_on_an_unconfirmed_recording_and_keeps_it`).
    pub async fn stop_daemon(&mut self) {
        let running = self.running.take().unwrap();
        let (recorder, latest) = (running.recorder.clone(), self.latest.clone());
        let confirm = tokio::spawn(async move {
            loop {
                let control = latest
                    .lock()
                    .unwrap()
                    .as_ref()
                    .and_then(mpsc::WeakSender::upgrade);
                if let Some(control) = control {
                    for chunk in recorder.pending().await {
                        let ack = control_msg::Msg::RecordingAck(proto::RecordingAck {
                            recording_id: chunk.meta.recording_id,
                            seq: chunk.meta.seq,
                            ok: true,
                            retry: false,
                        });
                        let _ = control.send(Ok(ControlMsg { msg: Some(ack) })).await;
                    }
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });
        running.shutdown().await;
        confirm.abort();
    }

    pub async fn shutdown(mut self) {
        self.stop_daemon().await;
        let _ = self.stop.send(true);
        self.server.abort();
    }
}

impl Drop for Stack {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
        self.server.abort();
    }
}

pub async fn open_pty(
    stack: &mut Stack,
    control: &Control,
    id: u64,
    window: &str,
    read_only: bool,
) -> Data {
    control
        .send(control_msg::Msg::OpenStream(proto::OpenStream {
            stream_id: id,
            kind: proto::StreamKind::Pty.into(),
            params: Some(proto::open_stream::Params::Pty(proto::PtyParams {
                window: window.into(),
                read_only,
                cols: 100,
                rows: 30,
                viewer: "@maya".into(),
            })),
        }))
        .await;
    stack.data(id).await
}

pub async fn poll(label: &str, mut condition: impl FnMut() -> bool) {
    tokio::time::timeout(LIMIT, async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timeout waiting for {label}"));
}

pub struct Echo {
    pub port: u16,
    pub accepted: Arc<std::sync::atomic::AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl Echo {
    pub async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = accepted.clone();
        let task = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                tokio::spawn(async move {
                    let (mut read, mut write) = stream.split();
                    let _ = tokio::io::copy(&mut read, &mut write).await;
                });
            }
        });
        Self {
            port,
            accepted,
            task,
        }
    }
}
impl Drop for Echo {
    fn drop(&mut self) {
        self.task.abort();
    }
}
