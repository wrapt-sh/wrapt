//! The connection over a real hub, tailer, replayer and graph authorizer (KR8 plan T11, T14).
//! Needs `WRAPT_TEST_DATABASE_URL`. The protocol cases live in `src/connection/tests.rs`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use serde_json::{Value, json};
use support::{CAP, Stack, World, describe, eventually, member, test_config, world};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use wrapt_core::auth::{AuthFuture, Authenticated, Authenticator, Credentials, Listener};
use wrapt_core::principal::Principal;
use wrapt_core::time::{Clock, ManualClock};
use wrapt_realtime::authorize::GraphAuthorizer;
use wrapt_realtime::connection::{ConnectionContext, ConnectionEnd, serve_connection};
use wrapt_realtime::metrics::Metrics;
use wrapt_realtime::transport::WsMessage;
use wrapt_realtime::transport::memory::pair;
use wrapt_testkit::manual_clock;

struct Fixed(Authenticated);

impl Authenticator for Fixed {
    fn authenticate<'a>(&'a self, _: &'a Credentials) -> AuthFuture<'a> {
        let a = self.0.clone();
        Box::pin(async move { Ok(a) })
    }
}

fn caller(principal: Principal) -> Authenticated {
    Authenticated {
        principal: Arc::new(principal),
        credential_id: uuid::Uuid::nil(),
        access_fingerprint: "fp-1".to_owned(),
        csrf_token: None,
    }
}

struct Wire {
    tx: mpsc::UnboundedSender<Result<WsMessage, wrapt_realtime::transport::TransportError>>,
    rx: mpsc::UnboundedReceiver<WsMessage>,
    task: JoinHandle<ConnectionEnd>,
}

impl Wire {
    fn send(&self, v: &Value) {
        self.tx.send(Ok(WsMessage::Text(v.to_string()))).unwrap();
    }

    /// The next `n` frames, described as the other database tests do.
    async fn frames(&mut self, n: usize) -> Vec<String> {
        let mut out = Vec::new();
        while out.len() < n {
            match tokio::time::timeout(CAP, self.rx.recv())
                .await
                .unwrap()
                .unwrap()
            {
                WsMessage::Text(t) => out.push(describe_frame(&serde_json::from_str(&t).unwrap())),
                WsMessage::Ping(_) => {}
                other => panic!("{other:?}"),
            }
        }
        out
    }
}

fn serve(stack: &Stack, metrics: &Arc<Metrics>, principal: Principal) -> Wire {
    let clock: Arc<dyn Clock> = manual_clock();
    let authorizer = GraphAuthorizer::new(
        stack.world.db().clone(),
        stack.world.graph.clone(),
        Arc::clone(&stack.world.registry),
        Arc::clone(&clock),
    );
    let auth = caller(principal);
    let cx = Arc::new(ConnectionContext {
        hub: Arc::clone(&stack.hub),
        resumer: Arc::new(stack.replayer.clone()),
        authorizer: Arc::new(authorizer),
        authenticator: Arc::new(Fixed(auth.clone())),
        config: stack.config.clone(),
        clock,
        metrics: Arc::clone(metrics),
        streams: None,
    });
    let (read, write, client) = pair();
    let task = tokio::spawn(async move {
        serve_connection(
            &cx,
            auth,
            Credentials {
                listener: Listener::Public,
                sandbox: None,
                session: Some("sess-FICTIONAL".to_owned()),
                authorization: None,
                client_ip: None,
            },
            read,
            write,
        )
        .await
    });
    Wire {
        tx: client.tx,
        rx: client.rx,
        task,
    }
}

/// As `describe`, plus `error:<sub>:<code>`.
fn describe_frame(frame: &Value) -> String {
    if frame["t"] == "error" {
        return format!(
            "error:{}:{}",
            frame["sub"].as_str().unwrap_or("-"),
            frame["code"].as_str().unwrap()
        );
    }
    describe(frame)
}

async fn updated_widgets(w: &World, n: usize) {
    let mut all = Vec::new();
    for i in 0..n {
        all.push(w.widget(&format!("W{i}")).await);
    }
    for (id, k) in &all {
        w.update(k, *id, 2).await;
    }
    w.publish().await;
}

#[tokio::test]
async fn the_wire_order_over_the_real_replayer_is_errors_welcome_replay_then_live() {
    let w = Arc::new(world().await);
    let s = Stack::start(&w, test_config()).await;
    updated_widgets(&w, 4).await;
    s.caught_up().await;
    let metrics = Arc::new(Metrics::default());
    let mut c = serve(&s, &metrics, member("bob"));
    c.send(
        &json!({"t": "hello", "client": "web/test", "resume": {"feed_seq": 2},
        "subs": [
            {"id": "c", "topic": "collection:widgets"},
            {"id": "x", "topic": "entity:WG-99"},
            {"id": "n", "topic": "collection:nope"},
            {"id": "e", "topic": "entity:WG-4"},
        ]}),
    );
    assert_eq!(
        c.frames(5).await,
        [
            "error:x:forbidden",
            "error:n:invalid_topic",
            "welcome",
            "change:WG-3:3:c",
            "change:WG-4:4:c+e",
        ]
    );
    // a change published afterwards arrives live, once
    let (id, key) = w.widget("Late").await;
    w.update(&key, id, 2).await;
    w.publish().await;
    assert_eq!(c.frames(1).await, ["change:WG-5:5:c"]);
    assert_eq!(metrics.snapshot().ws_connections, 1);
    assert_eq!(metrics.snapshot().ws_subscriptions, 2);
    drop(c.tx);
    assert_eq!(c.task.await.unwrap(), ConnectionEnd::ClientClosed);
    s.stop().await;
}

#[tokio::test]
async fn the_tailer_reports_the_feed_lag() {
    let w = Arc::new(world().await);
    // The events are stamped by the database's clock; the tailer's own clock runs an hour ahead.
    let ahead =
        wrapt_core::time::SystemClock.now().as_jiff() + jiff::SignedDuration::from_secs(3600);
    let clock = Arc::new(ManualClock::new(wrapt_core::Timestamp::from_jiff(ahead)));
    let s = Stack::start_clocked(&w, test_config(), false, clock).await;
    let metrics = Arc::new(Metrics::default());
    s.tailer.set_metrics(Arc::clone(&metrics));
    updated_widgets(&w, 2).await;
    s.caught_up().await;
    eventually(|| async {
        let lag = metrics.snapshot().realtime_feed_lag_seconds;
        (3590.0..3700.0).contains(&lag)
    })
    .await;
    s.stop().await;
}
