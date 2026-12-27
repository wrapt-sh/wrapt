//! T16, end to end over a real socket: notices that are lost on their way (KR8 plan D13;
//! M4).

#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use std::sync::Arc;
use std::time::Duration;

use support::server::{Options, Server};
use support::{eventually, test_config, user_id, world};
use tokio::sync::watch;
use wrapt_core::id::UserId;
use wrapt_realtime::broadcast::{
    BroadcastMessage, Broadcaster, PgBroadcaster, PgBroadcasterConfig,
};

const SERVER_LISTENER: &str = "rt-e2e-server";

fn config(app: &str) -> PgBroadcasterConfig {
    PgBroadcasterConfig {
        listener_application_name: app.to_owned(),
        // the listener stays down long enough for a notice to be published meanwhile
        reconnect_backoff: Duration::from_millis(700),
        retry_backoff: Duration::from_millis(50),
        ..PgBroadcasterConfig::default()
    }
}

fn notice(user: UserId, kind: &str) -> BroadcastMessage {
    BroadcastMessage::User {
        user_id: user,
        kind: kind.to_owned(),
        reference: None,
        id: None,
        acl: None,
        entity_id: None,
    }
}

#[tokio::test]
async fn a_lost_notice_is_reported_as_notify_lost_without_any_later_notice() {
    let world = Arc::new(world().await);
    let (stop_tx, mut stop_rx) = watch::channel(false);
    let shutdown = |mut rx: watch::Receiver<bool>| async move {
        let _ = rx.wait_for(|v| *v).await;
    };
    // the server's broadcaster, and another one (another process) that publishes
    let (mine, mine_task) = PgBroadcaster::spawn(
        world.db(),
        config(SERVER_LISTENER),
        shutdown(stop_tx.subscribe()),
    );
    let (theirs, theirs_task) = PgBroadcaster::spawn(
        world.db(),
        config("rt-e2e-publisher"),
        shutdown(stop_tx.subscribe()),
    );
    tokio::time::timeout(support::CAP, async {
        mine.wait_listening().await;
        theirs.wait_listening().await;
    })
    .await
    .unwrap();
    let _ = &mut stop_rx;

    let server = Server::start_with(
        &world,
        test_config(),
        Options {
            broadcaster: Some(Arc::clone(&mine) as Arc<dyn Broadcaster>),
            ..Options::default()
        },
    )
    .await;
    let subs = [
        ("u", "user:me"),
        ("a", "activity:home"),
        ("c", "collection:widgets"),
    ];
    let (mut ws, _) = server.open("bob", &subs, None).await;
    let bob = user_id("bob");

    // a notice flows while everything is up
    theirs.publish(notice(bob, "inbox.item.created"));
    assert_eq!(ws.until("notify:u:inbox.item.created").await.len(), 0);

    // the server's listener connection is terminated, and a notice is published meanwhile
    let generation = mine.listen_generation();
    let n = sqlx::query(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
         WHERE application_name = $1 AND datname = current_database()",
    )
    .bind(SERVER_LISTENER)
    .execute(world.test.admin())
    .await
    .unwrap()
    .rows_affected();
    assert_eq!(n, 1, "exactly one backend is the server's listener");
    theirs.publish(notice(bob, "inbox.item.lost"));

    // the new LISTEN alone tells the client; no later notice is published
    eventually(|| async { mine.listen_generation() > generation }).await;
    let resync = ws.next_frame().await.expect("the resync arrives by itself");
    assert_eq!(resync["t"], "resync", "{resync}");
    assert_eq!(resync["reason"], "notify_lost");
    let mut named: Vec<&str> = resync["subs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap())
        .collect();
    named.sort_unstable();
    assert_eq!(
        named,
        ["a", "u"],
        "the user:me and activity subscriptions, not the collection"
    );
    // and the lost notice never arrives
    assert_eq!(ws.sync().await, Vec::<String>::new());

    let _ = stop_tx.send(true);
    server.stop().await;
    mine_task.await.unwrap();
    theirs_task.await.unwrap();
}

#[tokio::test]
async fn upgrades_are_refused_until_the_broadcaster_listens_and_the_first_listen_resyncs() {
    let world = Arc::new(world().await);
    let (gate_tx, gate_rx) = watch::channel(false);
    let (stop_tx, _) = watch::channel(false);
    let mut stop_rx = stop_tx.subscribe();
    let cfg = PgBroadcasterConfig {
        hold_first_listen: Some(gate_rx),
        ..config(SERVER_LISTENER)
    };
    let (mine, mine_task) = PgBroadcaster::spawn(world.db(), cfg, async move {
        let _ = stop_rx.wait_for(|v| *v).await;
    });
    let server = Server::build_full(
        &world,
        test_config(),
        Options {
            broadcaster: Some(Arc::clone(&mine) as Arc<dyn Broadcaster>),
            ..Options::default()
        },
        |listener, router, _| {
            Box::pin(async move {
                axum::serve(
                    listener,
                    router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
                )
                .await
                .unwrap();
            })
        },
    )
    .await;
    let mut stop_rt = stop_tx.subscribe();
    let tasks = server.realtime.spawn(async move {
        let _ = stop_rt.wait_for(|v| *v).await;
    });
    // The tailer is ready quickly; the broadcaster is not listening, so the router says 503.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!server.realtime.is_ready());
    let error = server
        .connect(Some(support::server::APP_ORIGIN), Some("sess-alice"), None)
        .await
        .err()
        .expect("refused while the broadcaster is not listening");
    match &error {
        tokio_tungstenite::tungstenite::Error::Http(response) => {
            assert_eq!(response.status().as_u16(), 503);
        }
        other => panic!("{other:?}"),
    }
    // A notice published meanwhile (by another process) is lost; no client has seen anything
    // it would have refreshed.
    let (theirs, theirs_task) = PgBroadcaster::spawn(world.db(), config("rt-e2e-publisher"), {
        let mut rx = stop_tx.subscribe();
        async move {
            let _ = rx.wait_for(|v| *v).await;
        }
    });
    tokio::time::timeout(support::CAP, theirs.wait_listening())
        .await
        .unwrap();
    theirs.publish(notice(user_id("alice"), "inbox.item.created"));
    tokio::time::sleep(Duration::from_millis(200)).await;

    gate_tx.send(true).unwrap();
    tokio::time::timeout(support::CAP, server.realtime.wait_ready())
        .await
        .expect("ready once the broadcaster listens");
    assert!(server.realtime.is_ready());
    let mut ws = server.session("alice").await;
    ws.handshake().await;

    let _ = stop_tx.send(true);
    tasks.await.unwrap();
    mine_task.await.unwrap();
    theirs_task.await.unwrap();
    server.stop().await;
}
