//! KR11 D17: load before serving and one supervised refresher in each process.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::json;
use support::TestApp;
use support::realtime::{app, free_addr, serving};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use wrapt_app::cli::{ServeOptions, serve_with};
use wrapt_app::settings::{MAINTENANCE, Maintenance};
use wrapt_app::worker::{self, WorkerOptions};
use wrapt_core::Ctx;
use wrapt_settings::{SettingPatch, Settings, SettingsConfig, SettingsRegistry};

const CAP: Duration = Duration::from_secs(10);

fn handle(t: &TestApp, config: SettingsConfig) -> Settings {
    let registrations = t
        .app
        .platform
        .settings
        .registry()
        .iter()
        .map(|spec| {
            let origin = if spec.owner() == "system" {
                "platform"
            } else {
                spec.owner()
            };
            (origin.to_owned(), spec.clone())
        })
        .collect();
    Settings::new(
        t.app.platform.db.clone(),
        t.clock.clone(),
        SettingsRegistry::build(registrations).unwrap(),
        config,
    )
}

/// A second process writes before startup. The app under test must load it itself.
async fn prepare(t: &mut TestApp) -> (Settings, Arc<AtomicUsize>, Arc<Notify>) {
    let other = handle(t, SettingsConfig::default());
    let cx = Ctx::system("test", t.clock.clone());
    other
        .update(
            &cx,
            MAINTENANCE.name(),
            SettingPatch::Merge(json!({"read_only": true})),
            None,
        )
        .await
        .unwrap();
    let listens = Arc::new(AtomicUsize::new(0));
    let ready = Arc::new(Notify::new());
    let (count, wake) = (listens.clone(), ready.clone());
    t.app.platform.settings = handle(
        t,
        SettingsConfig {
            after_listen: Some(Arc::new(move || {
                count.fetch_add(1, Ordering::SeqCst);
                wake.notify_one();
            })),
            ..SettingsConfig::default()
        },
    );
    assert_eq!(
        t.app.platform.settings.get(&MAINTENANCE),
        Maintenance::default()
    );
    (other, listens, ready)
}

async fn observe(t: &TestApp, other: &Settings, listens: &AtomicUsize, ready: &Notify) {
    tokio::time::timeout(CAP, ready.notified())
        .await
        .expect("refresher listens");
    assert!(
        t.app.platform.settings.get(&MAINTENANCE).read_only,
        "startup loaded the override"
    );
    let cx = Ctx::system("test", t.clock.clone());
    other
        .update(&cx, MAINTENANCE.name(), SettingPatch::Reset, None)
        .await
        .unwrap();
    tokio::time::timeout(CAP, async {
        while t.app.platform.settings.get(&MAINTENANCE).read_only {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("another process's change arrives through NOTIFY");
    assert_eq!(
        listens.load(Ordering::SeqCst),
        1,
        "one refresher per process"
    );
}

#[tokio::test]
async fn serve_loads_before_readiness_and_refreshes_with_and_without_the_worker() {
    for with_worker in [false, true] {
        let listen = free_addr();
        let mut t = app(&[("WRAPT__SERVER__LISTEN", &listen.to_string())]).await;
        let (other, listens, ready) = prepare(&mut t).await;
        serving(&t, listen, with_worker, Duration::ZERO, |_| async {
            // serving waits for readiness first: this assertion must precede waiting for LISTEN.
            assert!(t.app.platform.settings.get(&MAINTENANCE).read_only);
            observe(&t, &other, &listens, &ready).await;
        })
        .await;
        assert_eq!(listens.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn worker_run_loads_and_refreshes_until_cancelled() {
    let mut t = app(&[]).await;
    let (other, listens, ready) = prepare(&mut t).await;
    let token = CancellationToken::new();
    let scenario = async {
        let _stop = token.clone().drop_guard();
        observe(&t, &other, &listens, &ready).await;
    };
    let (result, ()) = tokio::join!(
        worker::run(&t.app, WorkerOptions::default(), token.clone()),
        scenario
    );
    result.unwrap();
    assert_eq!(listens.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_settings_load_failure_stops_server_and_worker_startup() {
    let t = app(&[("WRAPT__SERVER__LISTEN", "127.0.0.1:0")]).await;
    sqlx::raw_sql("REVOKE SELECT ON settings.value FROM harness_settings")
        .execute(t.test.admin())
        .await
        .unwrap();
    let token = CancellationToken::new();
    token.cancel();
    assert!(
        serve_with(&t.app, ServeOptions::new(false), token.clone())
            .await
            .is_err()
    );
    assert!(
        worker::run(&t.app, WorkerOptions::default(), token)
            .await
            .is_err()
    );
}
