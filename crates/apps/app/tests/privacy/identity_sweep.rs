//! The worker's notices and identity's changes reaching a connected socket (KR10b K8.2, plan D14
//! and D15), over TCP through `wrapt_app::cli::serve` with the worker's tasks in the process:
//! an activity entry becomes `notify` on `activity:T-n`; a role change and a data-class grant
//! and revocation of the connected user each become `notify identity.grant.changed` on
//! `user:me`; and a change made by another process (a second app on the same database) reaches
//! the first server's socket within seconds, because the feed evicts the first process's
//! credential cache before the re-authentication sweep. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use support::realtime::{Ws, app, free_addr, login_as, maintenance, serving};
use support::{APP_ORIGIN, MAYA, TOM, TestApp, config, raw, session_cx};
use wrapt_app::{Overrides, ProcessRole, build_with};
use wrapt_core::principal::{DataClass, Role};
use wrapt_core::time::Clock;
use wrapt_identity::GrantTarget;

const WAIT: Duration = Duration::from_secs(5);

fn is_grant_notice(frame: &Value) -> bool {
    frame["t"] == "notify" && frame["sub"] == "u" && frame["kind"] == "identity.grant.changed"
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn an_activity_entry_for_a_task_notifies_its_activity_topic() {
    let listen = free_addr();
    let t = app(&[("WRAPT__SERVER__LISTEN", &listen.to_string())]).await;
    let (cookie, csrf) = login_as(&t, MAYA).await;
    serving(&t, listen, true, Duration::from_secs(2), |_| async {
        let headers = [
            ("Cookie", cookie.as_str()),
            ("Origin", APP_ORIGIN),
            ("X-CSRF-Token", csrf.as_str()),
            ("Content-Type", "application/json"),
        ];
        let res = raw(
            listen,
            "POST",
            "/api/v1/tasks",
            &headers,
            &json!({"title": "Activity task"}).to_string(),
        )
        .await;
        assert_eq!(res.status, 201, "{}", res.body);
        let key = res.json()["key"].as_str().unwrap().to_owned();

        let mut ws = Ws::connect(listen, Some(APP_ORIGIN), Some(&cookie))
            .await
            .unwrap();
        let topic = format!("activity:{key}");
        ws.hello(&[("a", &topic)]).await;
        maintenance(&mut ws, false, None).await;
        let res = raw(
            listen,
            "PATCH",
            &format!("/api/v1/tasks/{key}"),
            &headers,
            &json!({"title": "Renamed for activity", "expected_version": 1}).to_string(),
        )
        .await;
        assert_eq!(res.status, 200, "{}", res.body);

        // The worker's activity consumer writes the entries and tells the broadcaster.
        let notice = ws
            .until(Duration::from_secs(15), |f| {
                f["t"] == "notify" && f["sub"] == "a" && f["ref"] == key.as_str()
            })
            .await;
        assert!(
            notice["kind"]
                .as_str()
                .unwrap()
                .starts_with("activity.entry."),
            "{notice}"
        );
    })
    .await;
}

#[tokio::test]
async fn a_role_change_and_a_data_class_grant_and_revocation_notify_the_connected_user() {
    let listen = free_addr();
    let t = app(&[("WRAPT__SERVER__LISTEN", &listen.to_string())]).await;
    let (tom_cookie, _) = login_as(&t, TOM).await;
    serving(&t, listen, true, Duration::from_secs(2), |_| async {
        let mut ws = Ws::connect(listen, Some(APP_ORIGIN), Some(&tom_cookie))
            .await
            .unwrap();
        ws.hello(&[("u", "user:me")]).await;
        maintenance(&mut ws, false, None).await;
        let identity = &t.app.platform.identity;
        let admin = session_cx(&t, MAYA, Role::Admin, 60);

        identity.set_role(&admin, TOM, Role::Admin).await.unwrap();
        ws.until(WAIT, is_grant_notice).await;

        let grant = identity
            .grant_data_class(
                &admin,
                GrantTarget::User(TOM),
                DataClass::CrmPii,
                "support",
                None,
            )
            .await
            .unwrap();
        ws.until(WAIT, is_grant_notice).await;

        identity.revoke_grant(&admin, grant.id).await.unwrap();
        ws.until(WAIT, is_grant_notice).await;
    })
    .await;
}

/// A second app on the same database: another process, with its own identity cache.
async fn second_process(t: &TestApp) -> wrapt_app::App {
    let clock: Arc<dyn Clock> = t.clock.clone();
    build_with(
        config(&t.test, &[]),
        ProcessRole::Server,
        Overrides {
            db: Some(support::app_pool(&t.test).await),
            ddl: None,
            clock: Some(clock),
            extra: vec![],
            files: None,
            media_toolchain: None,
            clickhouse: None,
            mail_transport: None,
            internet_fetcher: None,
            search_backend: None,
            host_facts: None,
            move_hooks: None,
            terminal: None,
            pairing_join_port: None,
            official_marketplace: None,
        },
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn another_process_changing_the_role_reaches_the_socket_without_the_cache_ttl() {
    let listen = free_addr();
    let t = app(&[("WRAPT__SERVER__LISTEN", &listen.to_string())]).await;
    let other = second_process(&t).await;
    let (tom_cookie, _) = login_as(&t, TOM).await;
    serving(&t, listen, true, Duration::from_secs(2), |_| async {
        let mut ws = Ws::connect(listen, Some(APP_ORIGIN), Some(&tom_cookie))
            .await
            .unwrap();
        ws.hello(&[("u", "user:me")]).await;
        maintenance(&mut ws, false, None).await;

        // The change is made by the other process; this server's identity cache still holds
        // Tom as a member (its clock is manual, so the cache entry does not expire by itself).
        let admin = session_cx(&t, MAYA, Role::Admin, 60);
        other
            .platform
            .identity
            .set_role(&admin, TOM, Role::Admin)
            .await
            .unwrap();
        ws.until(WAIT, is_grant_notice).await;
    })
    .await;
}
