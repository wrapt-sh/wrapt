//! KR11 A7: release announcements across running releases, a restart, reset and rollback.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::net::SocketAddr;
use std::time::Duration;

use serde_json::{Value, json};
use support::realtime::{
    Ws, app, free_addr, login, maintenance, second_process, serving, serving_app,
};
use support::{APP_ORIGIN, TestApp, raw};
use wrapt_app::settings::announce_release;
use wrapt_core::Ctx;
use wrapt_core::time::Clock;

const A: &str = "2026.10.24+a";
const B: &str = "2026.10.24+b";
const MIN_B: &str = "2026.10.24";
const WAIT: Duration = Duration::from_secs(5);
const GRACE: Duration = Duration::from_millis(50);

async fn connect(addr: SocketAddr, cookie: &str, version: &str) -> Ws {
    let mut ws = Ws::connect(addr, Some(APP_ORIGIN), Some(cookie))
        .await
        .unwrap();
    let welcome = ws.hello(&[]).await;
    assert_eq!(welcome["t"], "welcome");
    assert_eq!(welcome["server_version"], version);
    maintenance(&mut ws, false, None).await;
    ws
}

fn release(version: &str, minimum: &str) -> Value {
    json!({"t": "system", "kind": "release", "server_version": version, "min_client_version": minimum})
}

/// A pong is an ordered barrier after welcome and any retained system frames.
async fn no_release_before_pong(ws: &mut Ws) {
    ws.send(json!({"t": "ping"})).await;
    ws.until(WAIT, |frame| {
        assert_ne!(frame["kind"], "release", "unexpected release: {frame}");
        frame["t"] == "pong"
    })
    .await;
}

async fn persisted(t: &TestApp) -> (Value, Vec<Value>) {
    let row =
        sqlx::query_scalar("SELECT to_jsonb(v) FROM settings.value v WHERE key = 'system.release'")
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    let audit = sqlx::query_scalar(
        "SELECT to_jsonb(a) FROM audit.entry a WHERE action LIKE 'settings.value.%' ORDER BY id",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    (row, audit)
}

#[tokio::test]
async fn announcements_are_audited_idempotent_and_follow_release_reset_restart_and_rollback_rules()
{
    let addr_a = free_addr();
    let addr_b = free_addr();
    let t = app(&[
        ("WRAPT__SERVER__LISTEN", &addr_a.to_string()),
        ("WRAPT__RELEASE__VERSION", A),
    ])
    .await;
    let b = second_process(
        &t,
        &[
            ("WRAPT__SERVER__LISTEN", &addr_b.to_string()),
            ("WRAPT__RELEASE__VERSION", B),
            ("WRAPT__RELEASE__MIN_CLIENT_VERSION", MIN_B),
        ],
    )
    .await;
    let (cookie, csrf) = login(&t).await;
    serving(&t, addr_a, false, GRACE, |_| async {
        Box::pin(serving_app(&b, addr_b, false, GRACE, |_| async {
            let mut ws_a = connect(addr_a, &cookie, A).await;
            let mut ws_b = connect(addr_b, &cookie, B).await;
            // Both instances started at this exact manual time: the rule includes equality.
            assert!(announce_release(&b).await.unwrap());
            let expected = json!({"server_version": B, "min_client_version": MIN_B});
            let (row, audit) = persisted(&t).await;
            let actor =
                serde_json::to_value(Ctx::system("deploy", t.clock.clone()).actor()).unwrap();
            assert_eq!(row["value"], expected);
            assert_eq!(row["version"], 2);
            assert_eq!(row["updated_by"], actor);
            assert_eq!(audit.len(), 1);
            assert_eq!(audit[0]["category"], "security");
            assert_eq!(audit[0]["action"], "settings.value.updated");
            assert_eq!(audit[0]["actor"], actor);
            assert_eq!(audit[0]["details"]["key"], "system.release");
            let announced_at = t.clock.now();

            assert_eq!(
                ws_a.until(WAIT, |f| f["kind"] == "release").await,
                release(B, MIN_B)
            );
            let mut new_a = connect(addr_a, &cookie, A).await;
            assert_eq!(new_a.next(WAIT).await.unwrap(), release(B, MIN_B));
            no_release_before_pong(&mut ws_b).await;
            let mut new_b = connect(addr_b, &cookie, B).await;
            no_release_before_pong(&mut new_b).await;

            // Changing the clock catches implementations that rewrite an equal announcement.
            t.clock.advance(jiff::SignedDuration::from_secs(1));
            assert!(!announce_release(&b).await.unwrap());
            assert_eq!(persisted(&t).await, (row, audit));

            let restart_addr = free_addr();
            let restarted = second_process(
                &t,
                &[
                    ("WRAPT__SERVER__LISTEN", &restart_addr.to_string()),
                    ("WRAPT__RELEASE__VERSION", A),
                ],
            )
            .await;
            assert!(t.clock.now() > announced_at);
            Box::pin(serving_app(
                &restarted,
                restart_addr,
                false,
                GRACE,
                |_| async {
                    let mut ws = connect(restart_addr, &cookie, A).await;
                    no_release_before_pong(&mut ws).await;
                },
            ))
            .await;

            let reset = raw(
                addr_a,
                "PATCH",
                "/api/v1/admin/settings/system.release",
                &[
                    ("Cookie", &cookie),
                    ("Origin", APP_ORIGIN),
                    ("X-CSRF-Token", &csrf),
                    ("Content-Type", "application/json"),
                ],
                &json!({"value": null}).to_string(),
            )
            .await;
            assert_eq!(reset.status, 200, "{}", reset.body);
            let mut reset_a = connect(addr_a, &cookie, A).await;
            no_release_before_pong(&mut reset_a).await;
            no_release_before_pong(&mut ws_a).await;

            t.clock.advance(jiff::SignedDuration::from_secs(1));
            assert!(announce_release(&t.app).await.unwrap());
            assert_eq!(
                ws_b.until(WAIT, |f| f["kind"] == "release").await,
                release(A, "0")
            );
            no_release_before_pong(&mut ws_a).await;
        }))
        .await;
    })
    .await;
}
