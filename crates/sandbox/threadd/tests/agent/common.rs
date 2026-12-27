use serde_json::{Value, json};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::{
    UnixStream,
    unix::{OwnedReadHalf, OwnedWriteHalf},
};
use wrapt_threadd::Settings;
use wrapt_threadd::socket::LineReader;

pub fn fixture(name: &str) -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/core")
        .join(format!("contract__{name}.snap"));
    let text = std::fs::read_to_string(path).unwrap();
    let json = text.splitn(3, "---").nth(2).unwrap();
    serde_json::from_str(json.trim()).unwrap()
}

pub fn settings(dir: &std::path::Path) -> Settings {
    use std::os::unix::fs::MetadataExt;
    Settings {
        run_dir: dir.join("run"),
        data_root: dir.join("data"),
        thread_json: dir.join("thread.json"),
        cert_dir: dir.join("missing-certs"),
        tunnel_config: dir.join("missing-config.json"),
        codex_auth_path: dir.join("codex-auth/auth.json"),
        credentials_file: dir.join("agent-credentials.env"),
        environment_base_file: dir.join("environment.base"),
        agent_env_file: dir.join("agent.env"),
        mcp_listen: "127.0.0.1:0".parse().unwrap(),
        socket_group: std::fs::metadata(dir).unwrap().gid().to_string(),
        ..Settings::default()
    }
}

pub fn temp() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("ga")
        .tempdir_in("/tmp")
        .unwrap()
}

pub struct Peer {
    pub read: LineReader<BufReader<OwnedReadHalf>>,
    pub write: OwnedWriteHalf,
}
impl Peer {
    pub async fn connect(settings: &Settings) -> Self {
        let socket = UnixStream::connect(settings.run_dir.join("control.sock"))
            .await
            .unwrap();
        let (read, write) = socket.into_split();
        Self {
            read: LineReader::new(BufReader::new(read)),
            write,
        }
    }
    pub async fn send(&mut self, v: Value) {
        self.write
            .write_all(format!("{v}\n").as_bytes())
            .await
            .unwrap();
    }
    pub async fn next(&mut self) -> Value {
        let bytes = tokio::time::timeout(std::time::Duration::from_secs(3), self.read.next_line())
            .await
            .unwrap()
            .unwrap()
            .expect("relay ended");
        serde_json::from_slice(&bytes).unwrap()
    }
    pub async fn kind(&mut self, t: &str) -> Value {
        loop {
            let v = self.next().await;
            if v["t"] == t {
                return v;
            }
        }
    }
    pub async fn bind(&mut self, generation: u64) {
        let mut binding = fixture("thread_binding");
        binding["generation"] = generation.into();
        self.send(json!({"t":"binding","binding":binding,"repo_urls":{"wrapt-example/shop":"https://git.wrapt.example/shop.git"}})).await;
        self.send(json!({"t":"ping"})).await;
        self.kind("pong").await;
    }
}

pub fn event(n: usize, kind: &str) -> Value {
    json!({"event_id":uuid::Uuid::new_v4(),"at":"2026-10-25T09:05:00.123Z","origin":"chat","kind":kind,"data":{"n":n}})
}
