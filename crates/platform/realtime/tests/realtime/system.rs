//! KR11 R1: current system state after welcome, live fan-out and silent clearing.

#![allow(clippy::expect_used)]
use crate::support;

use std::sync::Arc;

use serde_json::json;
use support::server::Server;
use support::{test_config, world};
use wrapt_realtime::SystemKind;
use wrapt_realtime::protocol::SystemBody;

#[tokio::test]
async fn system_state_follows_welcome_reaches_both_sockets_and_clears_for_new_sockets() {
    let world = Arc::new(world().await);
    let server = Server::start(&world, test_config()).await;
    server.realtime.set_system(
        SystemKind::Release,
        Some(SystemBody::Release {
            server_version: "2026.10.24+b".to_owned(),
            min_client_version: "2026.10.01".to_owned(),
        }),
    );
    server.realtime.set_system(
        SystemKind::Maintenance,
        Some(SystemBody::Maintenance {
            read_only: true,
            message: Some("Scheduled maintenance".to_owned()),
        }),
    );
    let current = vec![
        json!({"t": "system", "kind": "maintenance", "read_only": true, "message": "Scheduled maintenance"}),
        json!({"t": "system", "kind": "release", "server_version": "2026.10.24+b", "min_client_version": "2026.10.01"}),
    ];
    let mut alice = server.session("alice").await;
    alice.handshake().await;
    assert_eq!(alice.sync_values().await, current);
    let mut bob = server.session("bob").await;
    bob.handshake().await;
    assert_eq!(bob.sync_values().await, current);

    server.realtime.set_system(
        SystemKind::Maintenance,
        Some(SystemBody::Maintenance {
            read_only: false,
            message: None,
        }),
    );
    server.realtime.set_system(
        SystemKind::Release,
        Some(SystemBody::Release {
            server_version: "2026.10.24+c".to_owned(),
            min_client_version: "2026.10.24".to_owned(),
        }),
    );
    let updated = vec![
        json!({"t": "system", "kind": "maintenance", "read_only": false}),
        json!({"t": "system", "kind": "release", "server_version": "2026.10.24+c", "min_client_version": "2026.10.24"}),
    ];
    assert_eq!(alice.sync_values().await, updated);
    assert_eq!(bob.sync_values().await, updated);

    server.realtime.set_system(SystemKind::Maintenance, None);
    server.realtime.set_system(SystemKind::Release, None);
    assert!(alice.sync_values().await.is_empty());
    assert!(bob.sync_values().await.is_empty());
    let mut fresh = server.session("alice").await;
    fresh.handshake().await;
    assert!(
        fresh.sync_values().await.is_empty(),
        "only welcome after clearing"
    );
    server.stop().await;
}

/// The move's state (OV4f) is retained like the others: a socket that joins while the instance
/// is moving gets it after the welcome, and a change reaches every open socket.
#[tokio::test]
async fn the_move_state_is_retained_and_follows_changes() {
    let world = Arc::new(world().await);
    let server = Server::start(&world, test_config()).await;
    server.realtime.set_system(
        SystemKind::Move,
        Some(SystemBody::Move {
            state: "moving".to_owned(),
            moved_to: None,
        }),
    );
    let mut alice = server.session("alice").await;
    alice.handshake().await;
    assert_eq!(
        alice.sync_values().await,
        vec![json!({"t": "system", "kind": "move", "state": "moving"})]
    );
    server.realtime.set_system(
        SystemKind::Move,
        Some(SystemBody::Move {
            state: "normal".to_owned(),
            moved_to: None,
        }),
    );
    assert_eq!(
        alice.sync_values().await,
        vec![json!({"t": "system", "kind": "move", "state": "normal"})]
    );
    server.stop().await;
}
