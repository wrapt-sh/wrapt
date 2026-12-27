//! The realtime socket in the assembled server (KR10b K8.1, plan D13), over TCP through
//! `wrapt_app::cli::serve` and a `tokio-tungstenite` client: a session cookie with the app
//! origin connects, a task created over REST reaches the subscriber as a `change` frame that
//! echoes the request's `Idempotency-Key`, a wrong origin and missing credentials are refused,
//! readiness waits for the tailer, and a shutdown drains the socket (`1012`) before the server
//! stops. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::time::Duration;

use serde_json::json;
use support::realtime::{Ws, app, free_addr, login, maintenance, serving, wait_ready};
use support::{APP_ORIGIN, raw, serve_tcp};
use wrapt_app::http::{HttpOptions, Readiness};
use wrapt_app::realtime::ServerRealtime;

#[tokio::test]
async fn a_task_created_over_rest_reaches_a_subscriber_with_the_idempotency_key() {
    let listen = free_addr();
    let t = app(&[("WRAPT__SERVER__LISTEN", &listen.to_string())]).await;
    let (cookie, csrf) = login(&t).await;
    // The worker's publisher moves the outbox into the feed the tailer reads.
    serving(&t, listen, true, Duration::from_secs(2), |_| async {
        let mut ws = Ws::connect(listen, Some(APP_ORIGIN), Some(&cookie))
            .await
            .expect("the upgrade succeeds");
        let welcome = ws.hello(&[("s1", "collection:tasks")]).await;
        assert_eq!(welcome["t"], "welcome", "{welcome}");
        maintenance(&mut ws, false, None).await;

        let key = "idem-realtime-0001";
        let body = json!({"title": "Realtime task"}).to_string();
        let res = raw(
            listen,
            "POST",
            "/api/v1/tasks",
            &[
                ("Cookie", &cookie),
                ("Origin", APP_ORIGIN),
                ("X-CSRF-Token", &csrf),
                ("Content-Type", "application/json"),
                ("Idempotency-Key", key),
            ],
            &body,
        )
        .await;
        assert_eq!(res.status, 201, "{}", res.body);
        let created = res.json();
        let reference = created["key"].as_str().unwrap().to_owned();
        assert!(reference.starts_with("T-"), "{created}");

        let change = ws
            .until(Duration::from_secs(10), |f| f["t"] == "change")
            .await;
        assert_eq!(change["ref"], reference, "{change}");
        assert_eq!(change["client_key"], key, "{change}");
        assert_eq!(change["subs"], json!(["s1"]), "{change}");
    })
    .await;
}

#[tokio::test]
async fn the_upgrade_needs_the_app_origin_and_credentials() {
    let listen = free_addr();
    let t = app(&[("WRAPT__SERVER__LISTEN", &listen.to_string())]).await;
    let (cookie, _) = login(&t).await;
    serving(&t, listen, false, Duration::from_secs(2), |_| async {
        // A cookie with another origin is refused before the upgrade.
        let error = Ws::connect(listen, Some("https://evil.example"), Some(&cookie))
            .await
            .err()
            .expect("refused");
        match error {
            tokio_tungstenite::tungstenite::Error::Http(response) => {
                assert_eq!(response.status().as_u16(), 403);
            }
            other => panic!("expected an HTTP refusal, got {other:?}"),
        }
        // No credentials: the socket upgrades and is closed with 4401.
        let mut ws = Ws::connect(listen, Some(APP_ORIGIN), None).await.unwrap();
        loop {
            match ws.next(Duration::from_secs(10)).await {
                Ok(_) => {}
                Err(code) => {
                    assert_eq!(code, Some(4401));
                    break;
                }
            }
        }
    })
    .await;
}

#[tokio::test]
async fn a_pending_persons_socket_passes_the_http_gate_and_is_closed_4401_before_any_frame() {
    let listen = free_addr();
    let t = app(&[("WRAPT__SERVER__LISTEN", &listen.to_string())]).await;
    let (cookie, _) = login(&t).await;
    support::pending_user(&t, support::MAYA).await;
    serving(&t, listen, false, Duration::from_secs(2), |_| async {
        // The upgrade itself is allowed by the first-run gate (ADR-0109 §4); the handshake
        // closes the socket at once, so the very first thing the client sees is the close.
        let mut ws = Ws::connect(listen, Some(APP_ORIGIN), Some(&cookie))
            .await
            .expect("the upgrade succeeds");
        assert_eq!(
            ws.next(Duration::from_secs(10)).await.unwrap_err(),
            Some(4401)
        );
    })
    .await;
}

#[tokio::test]
async fn readiness_is_503_until_the_tailer_has_read_the_feed_and_then_200() {
    let t = app(&[]).await;
    let realtime = ServerRealtime::new(&t.app).unwrap();
    let readiness = Readiness::new();
    readiness.set_ready();
    let http = wrapt_app::http::app(
        &t.app,
        HttpOptions {
            readiness,
            realtime: Some(realtime.handle().clone()),
            ..HttpOptions::default()
        },
    )
    .unwrap();
    let (addr, token, handle) = serve_tcp(http).await;

    // The startup checks passed, but the tailer is not running yet.
    let res = raw(addr, "GET", "/api/health/ready", &[], "").await;
    assert_eq!(res.status, 503, "{}", res.body);
    realtime.start();
    wait_ready(addr).await;

    token.cancel();
    handle.await.unwrap().unwrap();
    realtime.shutdown().await;
}

#[tokio::test]
async fn a_shutdown_drains_the_socket_with_1012_before_the_server_stops() {
    let listen = free_addr();
    let t = app(&[("WRAPT__SERVER__LISTEN", &listen.to_string())]).await;
    let (cookie, _) = login(&t).await;
    serving(
        &t,
        listen,
        false,
        Duration::from_millis(300),
        |token| async move {
            let mut ws = Ws::connect(listen, Some(APP_ORIGIN), Some(&cookie))
                .await
                .unwrap();
            ws.hello(&[("s1", "collection:tasks")]).await;
            maintenance(&mut ws, false, None).await;
            token.cancel();
            // First the polite `reconnect`, then, when the grace has passed, the close `1012`.
            let mut saw_reconnect = false;
            loop {
                match ws.next(Duration::from_secs(10)).await {
                    Ok(frame) => saw_reconnect |= frame["t"] == "reconnect",
                    Err(code) => {
                        assert_eq!(code, Some(1012));
                        break;
                    }
                }
            }
            assert!(saw_reconnect, "the drain announces itself with `reconnect`");
        },
    )
    .await;
}

#[tokio::test]
async fn a_file_attached_to_and_removed_from_a_task_reaches_the_subscriber_as_updates() {
    let garage = wrapt_files::testing::GarageStore::connect().await;
    let Some(garage) = garage else {
        return;
    };
    garage.bucket("files").await;
    let store: std::sync::Arc<dyn wrapt_files::ObjectStore> = garage.store.clone();
    let listen = free_addr();
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    support::grant_platform_roles(&test).await;
    let cfg = support::config(&test, &[("WRAPT__SERVER__LISTEN", &listen.to_string())]);
    let t = support::build_with_files(
        test,
        cfg,
        Some((store, wrapt_files::FilesConfig::new(garage.prefix.clone()))),
    )
    .await;
    let cx = wrapt_core::Ctx::system("test", t.clock.clone());
    t.app
        .jobs
        .sync(t.test.db(), &cx, wrapt_jobs::Generation(1))
        .await
        .unwrap();
    t.app
        .platform
        .graph
        .sync_registry(t.test.db(), &cx)
        .await
        .unwrap();
    support::load_fixture_people(&t).await;
    let (cookie, csrf) = login(&t).await;

    serving(&t, listen, true, Duration::from_secs(2), |_| async {
        let headers = [
            ("Cookie", cookie.as_str()),
            ("Origin", APP_ORIGIN),
            ("X-CSRF-Token", csrf.as_str()),
            ("Content-Type", "application/json"),
        ];
        let created = raw(
            listen,
            "POST",
            "/api/v1/tasks",
            &headers,
            &json!({"title": "Task with a file"}).to_string(),
        )
        .await;
        assert_eq!(created.status, 201, "{}", created.body);
        let reference = created.json()["key"].as_str().unwrap().to_owned();

        let mut ws = Ws::connect(listen, Some(APP_ORIGIN), Some(&cookie))
            .await
            .expect("the upgrade succeeds");
        let topic = format!("entity:{reference}");
        let welcome = ws.hello(&[("s1", topic.as_str())]).await;
        assert_eq!(welcome["t"], "welcome", "{welcome}");

        let mut data = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        data.resize(100, 0);
        let registered = raw(
            listen,
            "POST",
            "/api/v1/files/uploads",
            &headers,
            &json!({
                "filename": "pic.png", "content_type": "image/png", "size": data.len(),
                "purpose": "attachment", "owner_ref": reference,
            })
            .to_string(),
        )
        .await;
        assert_eq!(registered.status, 201, "{}", registered.body);
        let ticket = registered.json();
        let id = ticket["upload_id"].as_str().unwrap().to_owned();
        let _ = rustls::crypto::ring::default_provider().install_default();
        let put = reqwest::Client::new()
            .put(ticket["parts"][0]["url"].as_str().unwrap())
            .body(data)
            .send()
            .await
            .unwrap();
        assert!(put.status().is_success());
        let done = raw(
            listen,
            "POST",
            &format!("/api/v1/files/uploads/{id}:complete"),
            &headers,
            "{}",
        )
        .await;
        assert_eq!(done.status, 200, "{}", done.body);

        let attached = ws
            .until(Duration::from_secs(15), |f| {
                f["t"] == "change" && f["event_type"] == "files.file.uploaded"
            })
            .await;
        assert_eq!(attached["ref"], reference, "{attached}");
        assert_eq!(attached["op"], "updated", "{attached}");

        let removed = raw(
            listen,
            "DELETE",
            &format!("/api/v1/files/{id}"),
            &headers,
            "",
        )
        .await;
        assert_eq!(removed.status, 204, "{}", removed.body);
        let detached = ws
            .until(Duration::from_secs(15), |f| {
                f["t"] == "change" && f["event_type"] == "files.file.removed"
            })
            .await;
        assert_eq!(detached["ref"], reference, "{detached}");
        assert_eq!(detached["op"], "updated", "{detached}");
        assert_ne!(detached["op"], "deleted");
    })
    .await;
}

#[tokio::test]
async fn the_project_topic_is_served_by_the_registry() {
    let listen = free_addr();
    let t = app(&[("WRAPT__SERVER__LISTEN", &listen.to_string())]).await;
    let (cookie, _csrf) = login(&t).await;
    serving(&t, listen, true, Duration::from_secs(2), |_| async {
        let mut ws = Ws::connect(listen, Some(APP_ORIGIN), Some(&cookie))
            .await
            .expect("the upgrade succeeds");
        // the Default project exists from the start and everyone is in it
        let first = ws.hello(&[("p", "project:default")]).await;
        assert_eq!(first["t"], "welcome", "{first}");
        // an unknown project is refused like an unknown topic
        let mut other = Ws::connect(listen, Some(APP_ORIGIN), Some(&cookie))
            .await
            .expect("the upgrade succeeds");
        let refused = other.hello(&[("p", "project:no-such-project")]).await;
        assert_eq!(refused["t"], "error", "{refused}");
        assert_eq!(refused["code"], "invalid_topic", "{refused}");
    })
    .await;
}
