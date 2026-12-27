//! Cross-process refresh, hooks and a deterministic concurrent reload (KR11 S6).

#![allow(clippy::expect_used)]

use crate::support;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use sqlx::PgPool;
use support::{FLAG, Fixture, LIMIT, seed};
use tokio::sync::{Notify, Semaphore, mpsc};
use tokio_util::sync::CancellationToken;
use wrapt_settings::{SettingPatch, Settings, SettingsConfig};

async fn wait_version(settings: &Settings, key: &str, version: i64, timeout: Duration) {
    tokio::time::timeout(timeout, async {
        loop {
            if settings
                .entry(key)
                .is_some_and(|entry| entry.version.get() == version)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("cache version deadline");
}

async fn listener_pid(pool: &PgPool, channel: &str, previous: Option<i32>) -> i32 {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let pid: Option<i32> = sqlx::query_scalar("SELECT pid FROM pg_stat_activity WHERE datname = current_database() AND query LIKE 'LISTEN%' AND position($1 in query) > 0 AND ($2::int IS NULL OR pid <> $2) LIMIT 1")
                .bind(channel).bind(previous).fetch_optional(pool).await.expect("listener pid");
            if let Some(pid) = pid { return pid; }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await.expect("listener connection deadline")
}

fn long_poll() -> SettingsConfig {
    SettingsConfig {
        refresh_interval: Duration::from_secs(60),
        ..SettingsConfig::default()
    }
}

#[tokio::test]
async fn notify_refreshes_a_change_from_another_process_within_two_seconds() {
    let f = Fixture::with_config(long_poll()).await;
    seed(f.test.admin(), LIMIT.name(), Some(json!(11)), 2).await;
    let stop = CancellationToken::new();
    let task = f.settings.spawn_refresher(stop.clone());
    listener_pid(f.test.admin(), "harness_settings", None).await;
    wait_version(&f.settings, LIMIT.name(), 2, Duration::from_secs(2)).await;
    let other = f.other(SettingsConfig::default());
    other
        .update(&f.cx, LIMIT.name(), SettingPatch::Merge(json!(22)), None)
        .await
        .expect("other process writes");
    wait_version(&f.settings, LIMIT.name(), 3, Duration::from_secs(2)).await;
    assert_eq!(f.settings.get(&LIMIT), 22);
    stop.cancel();
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .expect("shutdown deadline")
        .expect("refresher task");
}

#[tokio::test]
async fn a_missing_notification_is_seen_on_the_next_poll_and_not_before() {
    let (ready_tx, mut ready_rx) = mpsc::unbounded_channel();
    let (changed_tx, mut changed_rx) = mpsc::unbounded_channel();
    let interval = Duration::from_millis(200);
    let config = SettingsConfig {
        channel: "settings_without_notifications".into(),
        refresh_interval: interval,
        after_listen: Some(Arc::new(move || {
            ready_tx
                .send(tokio::time::Instant::now())
                .expect("listener readiness receiver");
        })),
        ..SettingsConfig::default()
    };
    let f = Fixture::with_config(config).await;
    f.settings.on_change(Arc::new(move |_, keys| {
        assert_eq!(keys, [LIMIT.name()]);
        changed_tx
            .send(tokio::time::Instant::now())
            .expect("change receiver");
    }));
    let stop = CancellationToken::new();
    let task = f.settings.spawn_refresher(stop.clone());
    let ready_at = tokio::time::timeout(Duration::from_secs(2), ready_rx.recv())
        .await
        .expect("listener initialization deadline")
        .expect("listener initialized and initial reload finished");
    assert_eq!(f.settings.get(&LIMIT), 10);
    f.other(SettingsConfig::default())
        .update(&f.cx, LIMIT.name(), SettingPatch::Merge(json!(20)), None)
        .await
        .expect("write on another channel");
    let changed_at = tokio::time::timeout(Duration::from_secs(2), changed_rx.recv())
        .await
        .expect("next poll deadline")
        .expect("poll installed the change");
    // The callback records the install time in the refresher itself, so a busy
    // test runner cannot mistake a late observation for an early notification.
    assert!(
        changed_at >= ready_at + interval,
        "change arrived before the first poll interval"
    );
    assert_eq!(
        f.settings.entry(LIMIT.name()).expect("entry").version.get(),
        2
    );
    assert_eq!(f.settings.get(&LIMIT), 20);
    stop.cancel();
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .expect("shutdown deadline")
        .expect("refresher task");
}

#[tokio::test]
async fn a_terminated_listener_reconnects_reloads_and_receives_later_changes() {
    let f = Fixture::with_config(long_poll()).await;
    seed(f.test.admin(), LIMIT.name(), Some(json!(11)), 2).await;
    let stop = CancellationToken::new();
    let task = f.settings.spawn_refresher(stop.clone());
    let pid = listener_pid(f.test.admin(), "harness_settings", None).await;
    wait_version(&f.settings, LIMIT.name(), 2, Duration::from_secs(2)).await;
    let terminated: bool = sqlx::query_scalar("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = current_database() AND pid = $1 AND query LIKE 'LISTEN%'")
        .bind(pid).fetch_one(f.test.admin()).await.expect("terminate only this test's listener");
    assert!(terminated);
    let other = f.other(SettingsConfig::default());
    other
        .update(&f.cx, LIMIT.name(), SettingPatch::Merge(json!(22)), None)
        .await
        .expect("change during reconnect");
    listener_pid(f.test.admin(), "harness_settings", Some(pid)).await;
    wait_version(&f.settings, LIMIT.name(), 3, Duration::from_secs(2)).await;
    other
        .update(&f.cx, LIMIT.name(), SettingPatch::Merge(json!(33)), None)
        .await
        .expect("change after reconnect");
    wait_version(&f.settings, LIMIT.name(), 4, Duration::from_secs(2)).await;
    assert_eq!(f.settings.get(&LIMIT), 33);
    stop.cancel();
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .expect("shutdown deadline")
        .expect("refresher task");
}

#[tokio::test]
async fn hooks_receive_only_raised_keys_including_the_post_commit_reload() {
    let f = Fixture::new().await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    f.settings.on_change(Arc::new({
        let seen = seen.clone();
        move |settings, keys| {
            let versions: Vec<_> = keys
                .iter()
                .map(|key| {
                    (
                        key.clone(),
                        settings.entry(key).expect("installed entry").version.get(),
                    )
                })
                .collect();
            seen.lock().expect("hook observations").push(versions);
        }
    }));
    assert!(
        f.settings
            .reload()
            .await
            .expect("defaults reload")
            .is_empty()
    );
    seed(f.test.admin(), LIMIT.name(), Some(json!(20)), 2).await;
    seed(f.test.admin(), FLAG.name(), Some(json!(true)), 3).await;
    assert_eq!(
        f.settings.reload().await.expect("changed reload"),
        [FLAG.name(), LIMIT.name()]
    );
    assert!(f.settings.reload().await.expect("same reload").is_empty());
    f.settings
        .update(&f.cx, LIMIT.name(), SettingPatch::Merge(json!(30)), None)
        .await
        .expect("local update reloads");
    f.settings
        .update(&f.cx, LIMIT.name(), SettingPatch::Merge(json!(30)), None)
        .await
        .expect("no-op has no hook");
    assert_eq!(
        *seen.lock().expect("observations"),
        vec![
            vec![(FLAG.name().into(), 3), (LIMIT.name().into(), 2)],
            vec![(LIMIT.name().into(), 3)]
        ]
    );
}

#[tokio::test]
async fn a_paused_old_read_cannot_regress_a_committed_update_or_its_hooks() {
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Semaphore::new(0));
    let once = Arc::new(AtomicBool::new(true));
    let config = SettingsConfig {
        before_install: Some(Arc::new({
            let entered = entered.clone();
            let release = release.clone();
            move || {
                let entered = entered.clone();
                let release = release.clone();
                let pause = once.swap(false, Ordering::SeqCst);
                Box::pin(async move {
                    if pause {
                        entered.notify_one();
                        release.acquire().await.expect("release old read").forget();
                    }
                })
            }
        })),
        ..SettingsConfig::default()
    };
    let f = Fixture::with_config(config).await;
    seed(f.test.admin(), LIMIT.name(), Some(json!(20)), 2).await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    f.settings.on_change(Arc::new({
        let seen = seen.clone();
        move |settings, keys| {
            assert_eq!(keys, [LIMIT.name()]);
            seen.lock()
                .expect("hook versions")
                .push(settings.entry(LIMIT.name()).expect("entry").version.get());
        }
    }));
    let reload = tokio::spawn({
        let settings = f.settings.clone();
        async move { settings.reload().await }
    });
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .expect("old read paused");
    let mut update = tokio::spawn({
        let settings = f.settings.clone();
        let cx = f.cx.clone();
        async move {
            settings
                .update(&cx, LIMIT.name(), SettingPatch::Merge(json!(30)), None)
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let version: i64 =
                sqlx::query_scalar("SELECT version FROM settings.value WHERE key = $1")
                    .bind(LIMIT.name())
                    .fetch_one(f.test.admin())
                    .await
                    .expect("committed version");
            if version == 3 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("update commits while reload is paused");
    assert!(
        tokio::time::timeout(Duration::from_millis(20), &mut update)
            .await
            .is_err(),
        "post-commit reload must wait for the same mutex"
    );
    assert_eq!(f.settings.get(&LIMIT), 10);
    release.add_permits(1);
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), reload)
            .await
            .expect("reload deadline")
            .expect("reload task")
            .expect("reload"),
        [LIMIT.name()]
    );
    let view = tokio::time::timeout(Duration::from_secs(2), update)
        .await
        .expect("update deadline")
        .expect("update task")
        .expect("update");
    assert_eq!(view.version.get(), 3);
    assert_eq!(f.settings.get(&LIMIT), 30);
    assert_eq!(
        f.settings.entry(LIMIT.name()).expect("entry").version.get(),
        3
    );
    assert_eq!(*seen.lock().expect("versions"), [2, 3]);
}

#[tokio::test]
async fn cancellation_ends_the_refresher_even_during_a_paused_reload() {
    let entered = Arc::new(Notify::new());
    let config = SettingsConfig {
        before_install: Some(Arc::new({
            let entered = entered.clone();
            move || {
                let entered = entered.clone();
                Box::pin(async move {
                    entered.notify_one();
                    std::future::pending::<()>().await;
                })
            }
        })),
        ..SettingsConfig::default()
    };
    let f = Fixture::with_config(config).await;
    let stop = CancellationToken::new();
    let task = f.settings.spawn_refresher(stop.clone());
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .expect("refresher reload started");
    stop.cancel();
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .expect("cancel interrupts reload")
        .expect("refresher task");
}
