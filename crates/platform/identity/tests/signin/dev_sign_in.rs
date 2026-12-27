//! The development sign-in is gone (plan real-sign-in-tests, task 2): the route answers 404, an old
//! `[identity.dev_sign_in]` section still loads (ignored, with one deprecation warning), and the
//! sign-in page offers the password form and, without the SPA, a reset form that works without a
//! script. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_core::future::BoxFuture;
use http::StatusCode;
use support::password::{ORIGIN, TOM_EMAIL, password_env};
use support::web::{get, post_form, send, shell};
use support::{base_config, fixture_with};
use tracing_subscriber::fmt::MakeWriter;
use uuid::Uuid;
use wrapt_identity::IdentityConfig;
use wrapt_identity::password::{PasswordResetNotifier, ResetNotice};

const OLD_FILE: &str = r#"
public_origin = "http://localhost:5173"

[dev_sign_in]
enabled = true
network = "container"
"#;

fn dev_form() -> http::Request<axum::body::Body> {
    post_form(
        "/auth/dev/sign-in",
        &[
            ("user", "0192f000-0000-7000-8000-00000000d001"),
            ("return", "/"),
        ],
        &[("origin", ORIGIN)],
    )
}

#[tokio::test]
async fn dev_sign_in_route_answers_404() {
    let f = support::fixture().await;
    let router = f.identity.router();
    let r = send(&router, dev_form()).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{r:?}");
    assert!(r.set_cookies().is_empty());

    // The same with the old configuration key set.
    let mut config = base_config();
    config.deprecated_dev_sign_in = Some(serde_json::json!({"enabled": true}));
    let f = fixture_with(config, vec![]).await;
    let router = f.identity.router();
    let r = send(&router, dev_form()).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{r:?}");
    assert!(r.set_cookies().is_empty());
    let page = send(&router, get("/auth/login", None)).await;
    assert!(
        !page.body.contains("Sign in as") && !page.body.contains("Maya Lind"),
        "{}",
        page.body
    );
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM identity.\"user\" WHERE NOT is_system")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 0, "nothing is seeded");
}

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl io::Write for Capture {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for Capture {
    type Writer = Capture;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

#[tokio::test]
async fn old_dev_sign_in_config_still_loads_with_one_warning() {
    let config: IdentityConfig = toml::from_str(OLD_FILE).expect("an old file still loads");
    assert!(config.deprecated_dev_sign_in.is_some());
    // A file without the section is unchanged.
    let clean: IdentityConfig =
        toml::from_str("public_origin = \"http://localhost:5173\"").unwrap();
    assert!(clean.deprecated_dev_sign_in.is_none());

    let capture = Capture::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(capture.clone())
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let f = fixture_with(config, vec![]).await;
    let logged = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    let lines: Vec<&str> = logged
        .lines()
        .filter(|l| l.contains("dev_sign_in"))
        .collect();
    assert_eq!(lines.len(), 1, "{logged}");
    assert!(lines[0].contains("deprecated"), "{}", lines[0]);
    drop(f);
}

#[tokio::test]
async fn login_serves_spa_redirect_without_dev_page() {
    let f = fixture_with(base_config(), vec![]).await;
    // An instance with people is set up; a fresh one sends every entry to /setup (OV1b D2).
    f.identity
        .load_fixture_people(&wrapt_identity::FIXTURE_PEOPLE)
        .await
        .unwrap();
    f.identity.set_spa_shell(shell());
    let router = f.identity.router();
    let r = send(&router, get("/auth/login?return=%2Ftasks", None)).await;
    assert_eq!(r.status, StatusCode::FOUND, "{r:?}");
    assert_eq!(r.location(), "/login?return=%2Ftasks");
}

/// Remembers every notice it is given.
#[derive(Default)]
struct Fake {
    sent: Mutex<Vec<(Uuid, String, String)>>,
}

impl PasswordResetNotifier for Fake {
    fn notify<'a>(&'a self, notice: &'a ResetNotice) -> BoxFuture<'a, ()> {
        self.sent
            .lock()
            .unwrap()
            .push((notice.reset_id, notice.to.clone(), notice.link.clone()));
        Box::pin(async {})
    }
}

#[tokio::test]
async fn login_without_spa_shows_the_reset_form_and_posting_it_sends_the_message() {
    let (f, router) = password_env().await;
    let fake = Arc::new(Fake::default());
    f.identity.set_password_reset_notifier(fake.clone());

    let page = send(&router, get("/auth/login", None)).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("Forgot your password?"), "{}", page.body);
    assert!(
        page.body
            .contains("action=\"/auth/password/reset-request\""),
        "{}",
        page.body
    );
    assert!(page.body.contains("action=\"/auth/password/sign-in\""));

    // A browser posts the page's form with `Origin: null` under no-referrer; fetch metadata decides.
    let posted = send(
        &router,
        post_form(
            "/auth/password/reset-request",
            &[("email", TOM_EMAIL)],
            &[("origin", "null"), ("sec-fetch-site", "same-origin")],
        ),
    )
    .await;
    assert_eq!(posted.status, StatusCode::ACCEPTED, "{posted:?}");
    assert!(posted.body.contains("Check your email"));
    for _ in 0..200 {
        if !fake.sent.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let sent = fake.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1, "the reset message was sent");
    assert_eq!(sent[0].1, TOM_EMAIL);
    assert!(sent[0].2.contains("/auth/password/reset#token="));
}
