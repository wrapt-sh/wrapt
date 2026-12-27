//! The generic registry is also the D7 integration surface for G7 preview transports.
#![allow(clippy::unwrap_used)]
use crate::common;
use common::{browser::*, *};
use serde_json::json;
use std::time::Duration;
use wrapt_console_api::{
    dto::{AccessCheck, Need},
    frames::ErrorCode,
};
use wrapt_gateway::{connections::ConnectionState, tunnel::Timings};

fn check(need: Need) -> AccessCheck {
    AccessCheck {
        id: uuid::Uuid::now_v7().to_string(),
        thread_key: "TH-1".into(),
        user_id: uuid::Uuid::from_u128(1).into(),
        need,
    }
}
#[tokio::test]
async fn generic_preview_leases_share_one_batch_and_freeze_reaction_with_other_transports() {
    let f = Fixture::with_timings(Timings {
        heartbeat_interval: Duration::from_secs(100),
        ..Timings::default()
    })
    .await;
    let registry = &f.running.state.connections;
    let console = registry.authorize(check(Need::ReadOnly)).await.unwrap();
    let ssh = registry.authorize(check(Need::Interactive)).await.unwrap();
    let preview_request = registry.authorize(check(Need::View)).await.unwrap();
    let preview_ws = registry.authorize(check(Need::View)).await.unwrap();
    f.core.state.access.lock().unwrap()["frozen"] = json!(true);
    step(ACCESS_RECHECK_INTERVAL).await;
    poll(|| matches!(preview_ws.current(), ConnectionState::Closed(_))).await;
    for lease in [&console, &ssh, &preview_request, &preview_ws] {
        assert_eq!(
            lease.current(),
            ConnectionState::Closed(ErrorCode::Forbidden)
        );
    }
    let batches: Vec<_> = f
        .core
        .requests("/access")
        .into_iter()
        .filter(|r| r.json["checks"].as_array().unwrap().len() == 4)
        .collect();
    assert_eq!(batches.len(), 1);
    drop((console, ssh, preview_request, preview_ws));
    assert!(registry.is_empty());
    f.running.shutdown().await;
}

#[tokio::test]
async fn successful_checks_extend_validity_and_missing_or_duplicate_answers_do_not() {
    let f = Fixture::new().await;
    let lease = f
        .running
        .state
        .connections
        .authorize(check(Need::View))
        .await
        .unwrap();
    let initial = lease.authorized_until().unwrap();
    step(ACCESS_RECHECK_INTERVAL).await;
    poll(|| lease.authorized_until().unwrap() > initial).await;
    let refreshed = lease.authorized_until().unwrap();
    f.core
        .state
        .overrides
        .lock()
        .unwrap()
        .insert(ACCESS.into(), (200, json!({"results":[]})));
    step(ACCESS_RECHECK_INTERVAL).await;
    poll(|| f.core.requests("/access").len() >= 3).await;
    assert_eq!(lease.authorized_until().unwrap(), refreshed);
    let mut result = f.core.state.access.lock().unwrap().clone();
    result["id"] = json!(lease.id());
    f.core.state.overrides.lock().unwrap().insert(
        ACCESS.into(),
        (200, json!({"results":[result.clone(),result]})),
    );
    step(ACCESS_RECHECK_INTERVAL).await;
    poll(|| f.core.requests("/access").len() >= 4).await;
    assert_eq!(lease.authorized_until().unwrap(), refreshed);
    assert!(matches!(lease.current(), ConnectionState::Authorized(_)));
    step(refreshed.saturating_duration_since(tokio::time::Instant::now())).await;
    assert_eq!(
        lease.current(),
        ConnectionState::Closed(ErrorCode::Unavailable)
    );
    drop(lease);
    f.running.shutdown().await;
}

#[tokio::test]
async fn new_connections_require_a_complete_non_frozen_ready_access_answer() {
    let f = Fixture::new().await;
    for (change, code) in [
        (
            json!({"allowed":false,"sandbox":null}),
            ErrorCode::Forbidden,
        ),
        (json!({"frozen":true}), ErrorCode::Forbidden),
        (
            json!({"sandbox":{"sandbox_id":"th-1","machine_id":"machine-1","state":"starting"}}),
            ErrorCode::ThreadSuspended,
        ),
    ] {
        let original = f.core.state.access.lock().unwrap().clone();
        for (k, v) in change.as_object().unwrap() {
            f.core.state.access.lock().unwrap()[k] = v.clone();
        }
        assert!(
            matches!(f.running.state.connections.authorize(check(Need::View)).await,Err(e) if e==code)
        );
        *f.core.state.access.lock().unwrap() = original;
    }
    f.core.status(ACCESS, 503);
    assert!(matches!(
        f.running
            .state
            .connections
            .authorize(check(Need::View))
            .await,
        Err(ErrorCode::Unavailable)
    ));
    assert!(f.running.state.connections.is_empty());
    f.running.shutdown().await;
}

use wrapt_tunnel_api::timing::ACCESS_RECHECK_INTERVAL;
