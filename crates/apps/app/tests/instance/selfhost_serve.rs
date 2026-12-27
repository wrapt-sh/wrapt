//! `serve_with` in the `selfhost` profile: `auto_migrate` and the web directory (OS3b D3, D7).
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::time::Duration;

use support::realtime::free_addr;
use support::{TestApp, build_on, config, raw};
use tokio_util::sync::CancellationToken;
use wrapt_app::ProcessRole;
use wrapt_app::cli::{ServeOptions, serve_with};
use wrapt_testkit::TestDb;

/// 32 fictional bytes as base64.
const PEPPER: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";

/// A selfhost app on an empty (unmigrated) database.
async fn selfhost(extra: &[(&str, &str)]) -> (TestApp, std::net::SocketAddr) {
    let test = TestDb::empty().await.unwrap();
    let listen = free_addr();
    let url = test.url_with_password();
    let listen_text = listen.to_string();
    let mut settings = vec![
        ("WRAPT_ENV", "selfhost"),
        ("WRAPT__MIGRATOR__URL", url.as_str()),
        ("WRAPT__PRIVACY__PEPPER", PEPPER),
        ("WRAPT__IDENTITY__PUBLIC_ORIGIN", "http://localhost:8080"),
        ("WRAPT__HTTP__APP_ORIGIN", "http://localhost:8080"),
        ("WRAPT__SERVER__LISTEN", listen_text.as_str()),
    ];
    settings.extend_from_slice(extra);
    let cfg = config(&test, &settings);
    (
        build_on(test, cfg, ProcessRole::Server, vec![]).await,
        listen,
    )
}

#[tokio::test]
async fn auto_migrate_migrates_an_empty_database_and_the_server_becomes_ready() {
    let (t, listen) = selfhost(&[]).await;
    assert!(t.app.platform.server.auto_migrate);
    let token = CancellationToken::new();
    let server = {
        let token = token.clone();
        let app = &t.app;
        async move { serve_with(app, ServeOptions::new(false), token).await }
    };
    let scenario = async {
        // Migrating takes a while before the listener binds: poll until it answers.
        tokio::time::timeout(Duration::from_secs(180), async {
            while tokio::net::TcpStream::connect(listen).await.is_err() {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        })
        .await
        .expect("listening in time");
        let res = raw(listen, "GET", "/api/health/ready", &[], "").await;
        assert_eq!(res.status, 200);
        token.cancel();
    };
    let (result, ()) = tokio::join!(server, scenario);
    result.unwrap();
}

#[tokio::test]
async fn without_auto_migrate_the_same_database_is_refused() {
    let (t, _) = selfhost(&[("WRAPT__SERVER__AUTO_MIGRATE", "false")]).await;
    let token = CancellationToken::new();
    token.cancel();
    let error = serve_with(&t.app, ServeOptions::new(false), token)
        .await
        .unwrap_err();
    assert!(!error.is_empty());
    // Nothing was migrated.
    let found: i64 =
        sqlx::query_scalar("SELECT count(*) FROM pg_namespace WHERE nspname = 'identity'")
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    assert_eq!(found, 0);
}

#[tokio::test]
async fn a_database_with_a_newer_unknown_version_is_refused_with_the_reason() {
    let (t, _) = selfhost(&[]).await;
    wrapt_app::migrate::run(&t.app, Some(1)).await.unwrap();
    // A newer binary applied a migration this one does not embed.
    sqlx::query(
        "INSERT INTO identity._sqlx_migrations \
         (version, description, success, checksum, execution_time) \
         VALUES (99999999999999, 'from a newer release', true, '\\x00', 1)",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
    let token = CancellationToken::new();
    token.cancel();
    let error = serve_with(&t.app, ServeOptions::new(false), token)
        .await
        .unwrap_err();
    assert!(error.contains("auto-migrate failed"), "{error}");
    assert!(error.contains("99999999999999"), "{error}");
}

#[tokio::test]
async fn a_web_dir_without_index_html_refuses_to_start() {
    let dir = tempfile::tempdir().unwrap();
    let (t, _) = selfhost(&[("WRAPT__WEB__DIR", dir.path().to_str().unwrap())]).await;
    let token = CancellationToken::new();
    token.cancel();
    let error = serve_with(&t.app, ServeOptions::new(false), token)
        .await
        .unwrap_err();
    assert!(error.contains("index.html"), "{error}");
}

/// Builds a selfhost composition for `role` with the loopback http origin; `None` is a build
/// error.
async fn selfhost_build(role: ProcessRole, listen: &str) -> Option<()> {
    let test = TestDb::empty().await.unwrap();
    let url = test.url_with_password();
    let cfg = config(
        &test,
        &[
            ("WRAPT_ENV", "selfhost"),
            ("WRAPT__MIGRATOR__URL", url.as_str()),
            ("WRAPT__PRIVACY__PEPPER", PEPPER),
            ("WRAPT__IDENTITY__PUBLIC_ORIGIN", "http://localhost:8080"),
            ("WRAPT__HTTP__APP_ORIGIN", "http://localhost:8080"),
            ("WRAPT__SERVER__LISTEN", listen),
        ],
    );
    let db = support::app_pool(&test).await;
    let built = Box::pin(wrapt_app::build_with(
        cfg,
        role,
        wrapt_app::Overrides {
            db: Some(db),
            ..wrapt_app::Overrides::default()
        },
    ))
    .await;
    built.ok().map(|_| ())
}

#[tokio::test]
async fn a_selfhost_worker_builds_with_the_loopback_http_origin() {
    assert!(
        selfhost_build(ProcessRole::Worker, "127.0.0.1:8080")
            .await
            .is_some()
    );
}

#[tokio::test]
async fn a_selfhost_server_on_a_non_loopback_address_still_refuses_the_http_origin() {
    assert!(
        selfhost_build(ProcessRole::Server, "192.0.2.10:8080")
            .await
            .is_none()
    );
}
