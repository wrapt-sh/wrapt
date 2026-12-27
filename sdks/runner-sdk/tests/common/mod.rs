//! Shared helpers for the protocol tests: raw JSON-line peers over `tokio::io::duplex`.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{
    AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, ReadHalf, WriteHalf, duplex,
};
use wrapt_runner_api::provider::*;

pub const WAIT: Duration = Duration::from_secs(10);

/// One end of a JSON-line conversation.
pub struct Raw {
    pub reader: BufReader<ReadHalf<DuplexStream>>,
    pub writer: WriteHalf<DuplexStream>,
    next_id: i64,
}

/// Two connected ends: (peer for the test, streams for the code under test).
pub fn pair() -> (Raw, (ReadHalf<DuplexStream>, WriteHalf<DuplexStream>)) {
    let (test_end, code_end) = duplex(1 << 20);
    let (r, w) = tokio::io::split(test_end);
    (
        Raw {
            reader: BufReader::new(r),
            writer: w,
            next_id: 0,
        },
        tokio::io::split(code_end),
    )
}

impl Raw {
    pub async fn send_raw(&mut self, bytes: &[u8]) {
        self.writer.write_all(bytes).await.unwrap();
        self.writer.flush().await.unwrap();
    }

    pub async fn send(&mut self, value: Value) {
        let mut line = value.to_string().into_bytes();
        line.push(b'\n');
        self.send_raw(&line).await;
    }

    /// Sends a request and returns its id.
    pub async fn request(&mut self, method: &str, params: Value) -> i64 {
        self.next_id += 1;
        let id = self.next_id;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
        id
    }

    pub async fn notify(&mut self, method: &str, params: Value) {
        self.send(json!({"jsonrpc": "2.0", "method": method, "params": params}))
            .await;
    }

    /// The next frame; `None` at end of stream.
    pub async fn next(&mut self) -> Option<Value> {
        let mut line = String::new();
        let read = tokio::time::timeout(WAIT, self.reader.read_line(&mut line))
            .await
            .expect("timed out waiting for a frame")
            .unwrap();
        if read == 0 {
            return None;
        }
        Some(serde_json::from_str(&line).unwrap())
    }

    pub async fn recv(&mut self) -> Value {
        self.next().await.expect("stream ended")
    }

    /// Sends a request and waits for the answer with that id (frames with other ids are an
    /// error here: callers that expect interleaving read frames themselves).
    pub async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.request(method, params).await;
        let frame = self.recv().await;
        assert_eq!(frame["id"], json!(id), "unexpected frame: {frame}");
        frame
    }

    pub async fn initialize(&mut self, versions: &[u32], conformance: bool) -> Value {
        self.call(
            "initialize",
            json!({"protocol_versions": versions, "profile": "test", "conformance": conformance}),
        )
        .await
    }

    pub async fn close_input(&mut self) {
        self.writer.shutdown().await.unwrap();
    }
}

pub fn launch() -> LaunchSettings {
    LaunchSettings {
        size: "4x16".parse().unwrap(),
        channel: ImageChannel::Stable,
        thread: Some("TH-42".parse().unwrap()),
    }
}

pub fn claim_req(label: &str) -> ClaimRequest {
    ClaimRequest {
        token: format!("{}-{label}", std::process::id()).parse().unwrap(),
        sandbox: format!("sb-{label}").parse().unwrap(),
        launch: launch(),
        zone: None,
    }
}

pub fn workspace_req(label: &str, machine: &Machine) -> WorkspaceRequest {
    WorkspaceRequest {
        token: format!("{}-ws-{label}", std::process::id())
            .parse()
            .unwrap(),
        sandbox: machine.sandbox.clone(),
        size_gb: 60,
        zone: machine.zone.clone(),
        launch: machine.launch.clone(),
        from: None,
    }
}
