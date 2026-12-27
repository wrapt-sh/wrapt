//! Secret lifecycle and loopback MCP contracts, driven through the real control socket.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::common;
#[path = "../g4b/credentials.rs"]
mod credentials;
#[path = "../g4b/forwarder.rs"]
mod forwarder;
#[path = "../g4b/seats.rs"]
mod seats;

use std::{path::Path, time::Duration};

use common::{Peer, fixture, settings, temp};
use serde_json::{Value, json};
use wrapt_threadd::{Settings, State, agent::Service};

/// A delivery of the agent token and, with `acme`, a harness credential that fills three variables.
fn credential(token: &str, acme: bool) -> Value {
    let mut delivery = agent_credential(token);
    if acme {
        delivery["credentials"] = json!({"acme-harness.acme": {
            "provider":"acme", "token":"fictional-acme-token", "base_url":"https://acme.example",
            "env":{"ACME_API_TOKEN":"token","ACME_API_URL":"base_url","ACME_BASE_URL":"base_url"},
        }});
    }
    delivery
}
fn agent_credential(token: &str) -> Value {
    let now = wrapt_core::time::Clock::now(&wrapt_core::time::SystemClock).as_jiff();
    json!({"t":"credentials", "agent": {
        "grant_id":"gr_fictional_1", "token":token,
        "expires_at":now.checked_add(Duration::from_secs(300)).unwrap(),
        "refresh_after":now.checked_add(Duration::from_secs(150)).unwrap()
    }})
}

async fn barrier(peer: &mut Peer) {
    peer.send(json!({"t":"ping"})).await;
    peer.kind("pong").await;
}

async fn start(cfg: &Settings) -> (Service, Peer) {
    let s = Service::start(cfg.clone(), State::default()).await.unwrap();
    let mut p = Peer::connect(cfg).await;
    p.kind("hello").await;
    (s, p)
}

async fn bind(p: &mut Peer, generation: u64, fence: u64, kind: &str) {
    let mut b = fixture("thread_binding");
    b["generation"] = generation.into();
    b["seat"]["fence"] = fence.into();
    b["seat"]["credential_type"] = kind.into();
    p.send(json!({"t":"binding", "binding":b})).await;
    let need = p.kind("need_credentials").await;
    assert_eq!(need["generation"], generation);
    assert!(need["request"].is_u64(), "{need}");
    barrier(p).await;
}

async fn acquire(
    s: &Service,
    p: &mut Peer,
    kind: &str,
    generation: u64,
    fence: u64,
) -> wrapt_threadd::seat::Activation {
    bind(p, generation, fence, kind).await;
    let seats = s.handle.seats();
    let task = tokio::spawn(async move { seats.acquire(Duration::from_secs(2)).await });
    assert_eq!(
        p.kind("need_seat").await,
        json!({"t":"need_seat","fence":fence})
    );
    let mut d = fixture("seat_delivery");
    d["fence"] = fence.into();
    d["credential_type"] = kind.into();
    d["secret"] = if kind == "codex_auth_json" {
        r#"{"token":"fictional-codex-original"}"#.into()
    } else {
        "fictional-claude-only-memory".into()
    };
    p.send(json!({"t":"seat","delivery":d})).await;
    task.await.unwrap().unwrap()
}

/// As [`acquire`] for a Codex seat with this `auth.json` text and login revision.
async fn acquire_doc(
    s: &Service,
    p: &mut Peer,
    generation: u64,
    fence: u64,
    secret: &str,
    login_revision: u64,
) -> Result<wrapt_threadd::seat::Activation, wrapt_threadd::seat::AcquireError> {
    bind(p, generation, fence, "codex_auth_json").await;
    let seats = s.handle.seats();
    let task = tokio::spawn(async move { seats.acquire(Duration::from_secs(5)).await });
    assert_eq!(
        p.kind("need_seat").await,
        json!({"t":"need_seat","fence":fence})
    );
    let mut d = fixture("seat_delivery");
    d["fence"] = fence.into();
    d["credential_type"] = "codex_auth_json".into();
    d["secret"] = secret.into();
    d["login_revision"] = login_revision.into();
    p.send(json!({"t":"seat","delivery":d})).await;
    task.await.unwrap()
}

fn assert_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
        mode
    );
}

fn files_contain(root: &Path, needle: &str) -> bool {
    std::fs::read_dir(root).unwrap().any(|entry| {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files_contain(&path, needle)
        } else {
            std::fs::read(path).is_ok_and(|b| String::from_utf8_lossy(&b).contains(needle))
        }
    })
}

async fn no_message(p: &mut Peer, kind: &str, duration: Duration) {
    assert!(
        tokio::time::timeout(duration, p.kind(kind)).await.is_err(),
        "unexpected {kind}"
    );
}
