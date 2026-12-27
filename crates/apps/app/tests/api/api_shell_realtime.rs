//! The shell's realtime notices through the composed server and worker over a real socket
//! (SV8a T4, plan D9): an item raised for a connected user reaches `user:me`, a comment edit and
//! a comment delete reach `activity:<subject>`, and a notice whose consumer had not run when the
//! worker went away is still delivered after the restart. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::net::SocketAddr;
use std::time::Duration;

use serde_json::{Value, json};
use support::realtime::{Ws, app, free_addr, login_as, serving, wait_for, wait_ready};
use support::{APP_ORIGIN, MAYA, TOM, raw};
use tokio_util::sync::CancellationToken;
use wrapt_app::cli::{ServeOptions, serve_with};
use wrapt_app::worker::{self, WorkerOptions};

/// Writes over TCP as the holder of `session`.
async fn write(
    addr: SocketAddr,
    session: &(String, String),
    method: &str,
    path: &str,
    content_type: &str,
    extra: &[(&str, &str)],
    body: &Value,
) -> support::Raw {
    let text = body.to_string();
    let mut headers = vec![
        ("Cookie", session.0.as_str()),
        ("Origin", APP_ORIGIN),
        ("X-CSRF-Token", session.1.as_str()),
        ("Content-Type", content_type),
    ];
    headers.extend_from_slice(extra);
    raw(addr, method, path, &headers, &text).await
}

async fn post(addr: SocketAddr, s: &(String, String), path: &str, body: Value) -> Value {
    let res = write(addr, s, "POST", path, "application/json", &[], &body).await;
    assert_eq!(res.status, 201, "{}", res.body);
    res.json()
}

/// The next `notify` frame of `kind` within 5 s (the activity consumer sends its own kinds on
/// the same topic).
async fn notice(ws: &mut Ws, kind: &str) -> Value {
    ws.until(Duration::from_secs(5), |f| {
        f["t"] == "notify" && f["kind"] == kind
    })
    .await
}

async fn task(addr: SocketAddr, maya: &(String, String)) {
    let created = post(addr, maya, "/api/v1/tasks", json!({"title": "Realtime"})).await;
    assert_eq!(created["key"], "T-1");
}

#[tokio::test]
async fn an_item_raised_for_a_connected_user_produces_a_notify_frame_on_user_me() {
    let listen = free_addr();
    let t = app(&[("WRAPT__SERVER__LISTEN", &listen.to_string())]).await;
    let maya = login_as(&t, MAYA).await;
    let tom = login_as(&t, TOM).await;
    serving(&t, listen, true, Duration::from_secs(2), |_| async {
        let mut ws = Ws::connect(listen, Some(APP_ORIGIN), Some(&tom.0))
            .await
            .expect("the upgrade succeeds");
        let welcome = ws.hello(&[("me", "user:me")]).await;
        assert_eq!(welcome["t"], "welcome", "{welcome}");
        task(listen, &maya).await;
        post(
            listen,
            &maya,
            "/api/v1/comments",
            json!({"subject": "T-1", "body_md": "Take a look, @tom"}),
        )
        .await;
        let notice = ws
            .until(Duration::from_secs(5), |f| f["t"] == "notify")
            .await;
        assert_eq!(notice["sub"], "me", "{notice}");
        assert_eq!(notice["kind"], "inbox.item.created", "{notice}");
    })
    .await;
}

#[tokio::test]
async fn a_comment_edit_and_a_comment_delete_each_produce_a_notify_frame_on_the_activity_topic() {
    let listen = free_addr();
    let t = app(&[("WRAPT__SERVER__LISTEN", &listen.to_string())]).await;
    let maya = login_as(&t, MAYA).await;
    let tom = login_as(&t, TOM).await;
    serving(&t, listen, true, Duration::from_secs(2), |_| async {
        task(listen, &maya).await;
        let mut ws = Ws::connect(listen, Some(APP_ORIGIN), Some(&tom.0))
            .await
            .expect("the upgrade succeeds");
        let welcome = ws.hello(&[("act", "activity:T-1")]).await;
        assert_eq!(welcome["t"], "welcome", "{welcome}");

        let comment = post(
            listen,
            &maya,
            "/api/v1/comments",
            json!({"subject": "T-1", "body_md": "first draft"}),
        )
        .await;
        let id = comment["id"].as_str().unwrap().to_owned();
        let created = notice(&mut ws, "comments.comment.created").await;
        assert_eq!(created["kind"], "comments.comment.created", "{created}");

        let edit = write(
            listen,
            &maya,
            "PATCH",
            &format!("/api/v1/comments/{id}"),
            "application/merge-patch+json",
            &[("If-Match", "\"1\"")],
            &json!({"body_md": "second draft"}),
        )
        .await;
        assert_eq!(edit.status, 200, "{}", edit.body);
        let edited = notice(&mut ws, "comments.comment.edited").await;
        assert_eq!(edited["sub"], "act", "{edited}");
        assert_eq!(edited["kind"], "comments.comment.edited", "{edited}");
        assert_eq!(edited["ref"], "T-1", "{edited}");

        let deleted = write(
            listen,
            &maya,
            "DELETE",
            &format!("/api/v1/comments/{id}"),
            "application/json",
            &[],
            &json!({}),
        )
        .await;
        assert_eq!(deleted.status, 204, "{}", deleted.body);
        let gone = notice(&mut ws, "comments.comment.deleted").await;
        assert_eq!(gone["sub"], "act", "{gone}");
        assert_eq!(gone["kind"], "comments.comment.deleted", "{gone}");
    })
    .await;
}

/// The composed server without a worker, a connected socket, an event that a worker published
/// and processed up to `inbox.items` but never gave to `shell.notify`; then a worker starts
/// ("the restart") and the notice arrives. The part of the worker's pipeline that ran is run by
/// hand on the composed app's own handles (publisher, then the consumer `inbox.items`), because a
/// kill at an exact point is not deterministic; the failing-publisher variant is in the shell
/// crate's `notify` tests.
#[tokio::test]
async fn a_notice_not_sent_before_the_worker_stopped_is_delivered_after_the_restart() {
    let listen = free_addr();
    let t = app(&[("WRAPT__SERVER__LISTEN", &listen.to_string())]).await;
    let maya = login_as(&t, MAYA).await;
    let tom = login_as(&t, TOM).await;

    let stop = CancellationToken::new();
    let server = serve_with(
        &t.app,
        ServeOptions {
            with_worker: false,
            drain_grace: Duration::from_secs(2),
        },
        stop.clone(),
    );
    let scenario = async {
        wait_for(listen).await;
        wait_ready(listen).await;
        let mut ws = Ws::connect(listen, Some(APP_ORIGIN), Some(&tom.0))
            .await
            .expect("the upgrade succeeds");
        let welcome = ws.hello(&[("me", "user:me")]).await;
        assert_eq!(welcome["t"], "welcome", "{welcome}");

        task(listen, &maya).await;
        post(
            listen,
            &maya,
            "/api/v1/comments",
            json!({"subject": "T-1", "body_md": "Do not miss this, @tom"}),
        )
        .await;

        // The first worker's life: it publishes the outbox and runs `inbox.items` (the item is
        // created, which emits `inbox.item.created`), and the publisher moves that event to the
        // feed; it never runs `shell.notify`.
        let cx = wrapt_core::Ctx::system("test", t.clock.clone());
        let events = &t.app.platform.events;
        let db = t.test.db();
        let publisher = events.publisher(db.clone(), cx.clone());
        while publisher.publish_batch().await.unwrap().published > 0 {}
        let runner = events
            .consumer_runner("inbox.items", db.clone(), cx.clone())
            .unwrap();
        runner.run_once().await.unwrap();
        while publisher.publish_batch().await.unwrap().published > 0 {}
        let items: i64 = sqlx::query_scalar("SELECT count(*) FROM shell.inbox_item")
            .fetch_one(t.test.admin())
            .await
            .unwrap();
        assert_eq!(items, 1, "the item exists");
        let notify_position: i64 = sqlx::query_scalar(
            "SELECT COALESCE(max(last_feed_seq), 0) FROM events.consumer WHERE name = 'shell.notify'",
        )
        .fetch_one(t.test.admin())
        .await
        .unwrap();
        assert_eq!(notify_position, 0, "shell.notify has not moved");

        // Nothing reaches the socket while no worker runs.
        let quiet = tokio::time::timeout(Duration::from_millis(800), async {
            loop {
                let frame = ws.next(Duration::from_secs(5)).await.expect("open");
                if frame["t"] == "notify" {
                    return frame;
                }
            }
        })
        .await;
        assert!(quiet.is_err(), "no notice before the worker is back");

        // The restart: a new worker process, with a pool of its own.
        let worker_app = wrapt_app::build_with(
            support::config(&t.test, &[]),
            wrapt_app::ProcessRole::Worker,
            wrapt_app::Overrides {
                clock: Some(t.clock.clone()),
                ..wrapt_app::Overrides::default()
            },
        )
        .await
        .unwrap();
        let worker_stop = CancellationToken::new();
        let restarted = worker::run(&worker_app, WorkerOptions::default(), worker_stop.clone());
        let wait = async {
            let notice = ws
                .until(Duration::from_secs(10), |f| f["t"] == "notify")
                .await;
            assert_eq!(notice["sub"], "me", "{notice}");
            assert_eq!(notice["kind"], "inbox.item.created", "{notice}");
            worker_stop.cancel();
        };
        let (result, ()) = tokio::join!(restarted, wait);
        result.unwrap();
        stop.cancel();
    };
    let (result, ()) = tokio::join!(server, scenario);
    result.unwrap();
}
