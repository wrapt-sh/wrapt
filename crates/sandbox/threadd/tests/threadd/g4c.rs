//! Session archives exercised through the real control relay, with temporary agent homes.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]
#[path = "../g4c/archive.rs"]
mod archive;
use crate::common;
#[path = "../g4c/restore.rs"]
mod restore;
#[path = "../g4c/shutdown.rs"]
mod shutdown;

use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use common::{fixture, settings, temp};
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use wrapt_threadd::{
    Settings, State,
    agent::{Config, Service},
    archive::RestoreResult,
};

const SESSION: &str = "0190a1b2-0000-7000-8000-00000000000b";
const CLAUDE_PATH: &str =
    "projects/-data-workspace-shop/0190a1b2-0000-7000-8000-00000000000b.jsonl";
const CODEX_PATH: &str =
    "sessions/2026/10/25/rollout-2026-10-25T09-05-00-0190a1b2-0000-7000-8000-00000000000b.jsonl";

// Ping barriers retain other envelopes: an ACK can unblock shutdown before its pong.
struct Peer {
    wire: common::Peer,
    pending: std::collections::VecDeque<Value>,
}
impl Peer {
    async fn connect(cfg: &Settings) -> Self {
        Self {
            wire: common::Peer::connect(cfg).await,
            pending: Default::default(),
        }
    }
    async fn send(&mut self, message: Value) {
        self.wire.send(message).await;
    }
    async fn kind(&mut self, kind: &str) -> Value {
        if let Some(i) = self.pending.iter().position(|v| v["t"] == kind) {
            return self.pending.remove(i).unwrap();
        }
        loop {
            let message = self.wire.next().await;
            if message["t"] == kind {
                return message;
            }
            self.pending.push_back(message);
        }
    }
    async fn bind(&mut self, generation: u64) {
        let mut binding = fixture("thread_binding");
        binding["generation"] = generation.into();
        self.send(json!({"t":"binding","binding":binding})).await;
        barrier(self).await;
    }
}

async fn start(cfg: &Settings, config: Config) -> (Service, Peer) {
    let s = Service::start_with_config(cfg.clone(), State::default(), config)
        .await
        .unwrap();
    let mut p = Peer::connect(cfg).await;
    p.kind("hello").await;
    (s, p)
}

fn home(cfg: &Settings, agent: &str) -> PathBuf {
    cfg.data_root.join("home").join(format!(".{agent}"))
}

fn write_session(cfg: &Settings, agent: &str, path: &str, content: &[u8]) -> PathBuf {
    let path = home(cfg, agent).join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, content).unwrap();
    path
}

fn digest(content: &[u8]) -> String {
    format!("{:x}", Sha256::digest(content))
}

fn encoded(content: &[u8]) -> String {
    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    gz.write_all(content).unwrap();
    STANDARD.encode(gz.finish().unwrap())
}

fn random_bytes(n: usize) -> Vec<u8> {
    let mut x = 0x1234_5678_9abc_def0_u64;
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x.to_le_bytes()[0]
        })
        .collect()
}

async fn collect_archive(p: &mut Peer) -> Vec<Value> {
    let first = p.kind("archive").await;
    let parts = first["parts"].as_u64().unwrap();
    let mut all = vec![first];
    for _ in 1..parts {
        all.push(p.kind("archive").await);
    }
    all
}

fn verify_archive(parts: &[Value], agent: &str, path: &str, content: &[u8]) {
    let first = &parts[0];
    assert!(uuid::Uuid::parse_str(first["id"].as_str().unwrap()).is_ok());
    let mut text = String::new();
    for (i, part) in parts.iter().enumerate() {
        assert_eq!(part["t"], "archive");
        assert_eq!(part["id"], first["id"]);
        assert_eq!(part["agent"], agent);
        assert_eq!(part["session_id"], SESSION);
        assert_eq!(part["path"], path);
        assert_eq!(part["sha256"], digest(content));
        assert_eq!(part["part"], i);
        assert_eq!(part["parts"], parts.len());
        let slice = part["content_b64"].as_str().unwrap();
        assert!(slice.len() <= 768 * 1024);
        assert!(serde_json::to_vec(part).unwrap().len() + 1 < 1024 * 1024);
        text.push_str(slice);
    }
    let compressed = STANDARD.decode(text).unwrap();
    let mut restored = Vec::new();
    GzDecoder::new(compressed.as_slice())
        .read_to_end(&mut restored)
        .unwrap();
    assert_eq!(restored, content);
}

async fn ack(p: &mut Peer, archive: &Value, result: &str) {
    p.send(json!({"t":"archive_ack","id":archive["id"],"result":result}))
        .await;
    barrier(p).await;
}

async fn barrier(p: &mut Peer) {
    p.send(json!({"t":"ping"})).await;
    p.kind("pong").await;
}

async fn no_message(p: &mut Peer, kind: &str) {
    assert!(
        tokio::time::timeout(Duration::from_millis(120), p.kind(kind))
            .await
            .is_err(),
        "unexpected {kind}"
    );
}

fn assert_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
        mode
    );
}

fn restore_parts(agent: &str, path: &str, content: &[u8], chunk: usize) -> Vec<Value> {
    let text = encoded(content);
    let slices: Vec<_> = text.as_bytes().chunks(chunk).collect();
    slices
        .iter()
        .enumerate()
        .map(|(part, slice)| {
            json!({
                "t":"restore_session", "agent":agent,"session_id":SESSION,"path":path,
                "sha256":digest(content),"part":part,"parts":slices.len(),
                "content_b64":std::str::from_utf8(slice).unwrap()
            })
        })
        .collect()
}

async fn begin_restore(
    s: &Service,
    p: &mut Peer,
    agent: &'static str,
) -> tokio::task::JoinHandle<RestoreResult> {
    let archive = s.handle.archive();
    let task = tokio::spawn(async move {
        archive
            .restore_if_missing(agent, SESSION, Duration::from_secs(3))
            .await
    });
    assert_eq!(
        p.kind("need_restore").await,
        json!({"t":"need_restore","agent":agent,"session_id":SESSION})
    );
    task
}
