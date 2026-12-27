//! KR11 A5: settings drive retained system state through the served WebSocket.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::time::Duration;

use serde_json::json;
use support::realtime::{Ws, app, free_addr, login, maintenance, second_process, serving};
use support::{APP_ORIGIN, raw};
use wrapt_core::Ctx;
use wrapt_settings::SettingPatch;

#[tokio::test]
async fn maintenance_defaults_updates_and_reconnects_follow_the_settings() {
    let listen = free_addr();
    let t = app(&[("WRAPT__SERVER__LISTEN", &listen.to_string())]).await;
    let (cookie, csrf) = login(&t).await;
    serving(&t, listen, false, Duration::from_millis(50), |_| async {
        let mut ws = Ws::connect(listen, Some(APP_ORIGIN), Some(&cookie))
            .await
            .unwrap();
        assert_eq!(ws.hello(&[]).await["t"], "welcome");
        maintenance(&mut ws, false, None).await;

        let response = raw(
            listen,
            "PATCH",
            "/api/v1/admin/settings/system.maintenance",
            &[
                ("Cookie", &cookie),
                ("Origin", APP_ORIGIN),
                ("X-CSRF-Token", &csrf),
                ("Content-Type", "application/json"),
            ],
            &json!({"value": {"read_only": true, "message": "Upgrade in progress"}}).to_string(),
        )
        .await;
        assert_eq!(response.status, 200, "{}", response.body);
        maintenance(&mut ws, true, Some("Upgrade in progress")).await;

        let mut reconnect = Ws::connect(listen, Some(APP_ORIGIN), Some(&cookie))
            .await
            .unwrap();
        assert_eq!(reconnect.hello(&[]).await["t"], "welcome");
        maintenance(&mut reconnect, true, Some("Upgrade in progress")).await;
    })
    .await;
}

#[tokio::test]
async fn another_process_updates_open_sockets_through_the_settings_refresher() {
    let listen = free_addr();
    let t = app(&[("WRAPT__SERVER__LISTEN", &listen.to_string())]).await;
    let other = second_process(&t, &[]).await;
    let (cookie, _) = login(&t).await;
    serving(&t, listen, false, Duration::from_millis(50), |_| async {
        let mut ws = Ws::connect(listen, Some(APP_ORIGIN), Some(&cookie))
            .await
            .unwrap();
        assert_eq!(ws.hello(&[]).await["t"], "welcome");
        maintenance(&mut ws, false, None).await;
        other
            .platform
            .settings
            .update(
                &Ctx::system("test", t.clock.clone()),
                "system.maintenance",
                SettingPatch::Merge(json!({"read_only": true, "message": "Scheduled work"})),
                None,
            )
            .await
            .unwrap();
        maintenance(&mut ws, true, Some("Scheduled work")).await;
    })
    .await;
}

#[tokio::test]
async fn startup_load_applies_persisted_maintenance_before_readiness() {
    let listen = free_addr();
    let t = app(&[("WRAPT__SERVER__LISTEN", &listen.to_string())]).await;
    let other = second_process(&t, &[]).await;
    other
        .platform
        .settings
        .update(
            &Ctx::system("test", t.clock.clone()),
            "system.maintenance",
            SettingPatch::Merge(json!({"read_only": true})),
            None,
        )
        .await
        .unwrap();
    let (cookie, _) = login(&t).await;
    serving(&t, listen, false, Duration::from_millis(50), |_| async {
        let mut ws = Ws::connect(listen, Some(APP_ORIGIN), Some(&cookie))
            .await
            .unwrap();
        assert_eq!(ws.hello(&[]).await["t"], "welcome");
        maintenance(&mut ws, true, None).await;
    })
    .await;
}
