//! OS6c B2 and B3: the operator's `setup-token` and `admin` commands and the start-up notice, run
//! against the assembled app on a fresh database. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::{Arc, Mutex};

use sqlx::query_scalar;
use support::{app_with, load_fixture_people};
use wrapt_app::cli::{AdminCommand, run_admin, run_setup_token, setup_notice};
use wrapt_identity::SetupState;

const EMAIL: &str = "ada@wrapt.example";

fn create(email: &str) -> AdminCommand {
    AdminCommand::Create {
        email: email.to_owned(),
        name: Some("Ada Quill".to_owned()),
        force_additional: false,
        complete_setup: false,
        enable_password: false,
    }
}

fn link_of(lines: &[String], prefix: &str) -> String {
    let matching: Vec<&String> = lines.iter().filter(|l| l.starts_with(prefix)).collect();
    assert_eq!(matching.len(), 1, "{lines:?}");
    matching[0][prefix.len()..].trim().to_owned()
}

#[derive(Clone, Default)]
struct LogCapture(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogCapture {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogCapture {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

fn global_capture() -> LogCapture {
    static CAPTURE: std::sync::OnceLock<LogCapture> = std::sync::OnceLock::new();
    CAPTURE
        .get_or_init(|| {
            let capture = LogCapture::default();
            let subscriber = tracing_subscriber::fmt()
                .with_ansi(false)
                .with_max_level(tracing::Level::TRACE)
                .with_writer(capture.clone())
                .finish();
            let _ = tracing::subscriber::set_global_default(subscriber);
            capture
        })
        .clone()
}

#[tokio::test]
async fn setup_token_prints_a_link_line_and_a_code_line_and_rotate_burns_the_earlier_links() {
    let t = app_with(vec![]).await;
    let first = run_setup_token(&t.app, false).await.unwrap();
    let link = link_of(&first, "setup link: ");
    assert!(link.starts_with("http://localhost:5173/setup#token=wsetup_"));
    // The token is on exactly two lines: the link and the code under it (OV1b D3).
    let token = link.split_once("token=").unwrap().1;
    assert_eq!(first.iter().filter(|l| l.contains(token)).count(), 2);
    assert_eq!(link_of(&first, "setup code: "), token);
    assert!(token.starts_with("wsetup_"));
    assert_eq!(
        first[1],
        format!("setup code: {token}"),
        "right under the link"
    );
    assert!(
        !first.iter().any(|l| l.contains("setup-token")),
        "{first:?}"
    );
    let live = || async {
        query_scalar::<_, i64>("SELECT count(*) FROM identity.setup_token WHERE used_at IS NULL")
            .fetch_one(t.test.admin())
            .await
            .unwrap()
    };
    assert_eq!(live().await, 1);
    run_setup_token(&t.app, false).await.unwrap();
    assert_eq!(live().await, 2);
    run_setup_token(&t.app, true).await.unwrap();
    assert_eq!(live().await, 1);
}

#[tokio::test]
async fn setup_token_fails_in_one_line_when_complete_or_an_admin_exists() {
    let t = app_with(vec![]).await;
    // A pending instance with an admin (created by the CLI without completing setup).
    run_admin(&t.app, create(EMAIL)).await.unwrap();
    let error = run_setup_token(&t.app, false).await.unwrap_err();
    assert!(error.contains("admin already exists"), "{error}");
    assert!(
        !error.contains('\n') && !error.contains("wsetup_"),
        "{error}"
    );

    // A completed instance.
    let done = app_with(vec![]).await;
    load_fixture_people(&done).await;
    assert_eq!(
        done.app.platform.identity.instance().state().await.unwrap(),
        SetupState::Complete
    );
    let error = run_setup_token(&done.app, false).await.unwrap_err();
    assert!(error.contains("setup is complete"), "{error}");
    assert!(!error.contains('\n'), "{error}");
}

#[tokio::test]
async fn admin_create_and_reset_password_print_their_link_once_and_audit_without_secrets() {
    let t = app_with(vec![]).await;
    let lines = run_admin(&t.app, create(EMAIL)).await.unwrap();
    let link = link_of(&lines, "password link: ");
    let token = link.split_once('#').unwrap().1.to_owned();
    assert_eq!(lines.iter().filter(|l| l.contains(&token)).count(), 1);
    assert!(
        lines.iter().all(|l| !l.contains(EMAIL)),
        "the address is not echoed: {lines:?}"
    );
    // A second admin needs --force-additional.
    let error = run_admin(&t.app, create("grace@wrapt.example"))
        .await
        .unwrap_err();
    assert!(error.contains("admin already exists"), "{error}");

    let reset = run_admin(
        &t.app,
        AdminCommand::ResetPassword {
            email: EMAIL.to_owned(),
            enable_password: false,
        },
    )
    .await
    .unwrap();
    assert!(link_of(&reset, "password link: ").contains("#token="));
    let unknown = run_admin(
        &t.app,
        AdminCommand::ResetPassword {
            email: "nobody@wrapt.example".to_owned(),
            enable_password: false,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(unknown, "no such person");

    let rows: Vec<String> = query_scalar(
        "SELECT row_to_json(x)::text FROM audit.entry x WHERE action LIKE 'admin_cli.%'",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    assert!(!rows.is_empty());
    for row in rows {
        assert!(
            !row.contains(&token) && !row.contains(EMAIL) && !row.contains("wpr_"),
            "{row}"
        );
    }
}

#[tokio::test]
async fn the_start_up_notice_has_a_link_and_a_code_line_once_and_never_for_complete_or_admin_instances()
 {
    let t = app_with(vec![]).await;
    let notice = setup_notice(&t.app)
        .await
        .unwrap()
        .expect("a fresh database");
    assert!(notice.contains("http://localhost:5173/setup#token=wsetup_"));
    let lines: Vec<&str> = notice.lines().collect();
    assert_eq!(lines.len(), 2, "{notice}");
    let token = notice
        .split_once("#token=")
        .unwrap()
        .1
        .split(' ')
        .next()
        .unwrap();
    assert_eq!(lines[1], format!("setup code: {token}"));
    assert!(!notice.contains("setup-token"), "{notice}");
    // A live token exists now: nothing more to print.
    assert_eq!(setup_notice(&t.app).await.unwrap(), None);

    // Pending but with an admin.
    let with_admin = app_with(vec![]).await;
    run_admin(&with_admin.app, create(EMAIL)).await.unwrap();
    assert_eq!(setup_notice(&with_admin.app).await.unwrap(), None);

    // Complete.
    let done = app_with(vec![]).await;
    load_fixture_people(&done).await;
    assert_eq!(setup_notice(&done.app).await.unwrap(), None);
}

#[tokio::test]
async fn no_tracing_event_carries_a_token_a_link_or_the_address() {
    let t = app_with(vec![]).await;
    // A process-wide subscriber: the work spans threads, and a per-thread default loses events
    // when other tests run in parallel. Every test in this binary then logs into the capture, and
    // none of them may leak a secret either.
    let capture = global_capture();
    let notice = setup_notice(&t.app).await.unwrap().unwrap();
    let rotated = run_setup_token(&t.app, true).await.unwrap();
    let created = run_admin(&t.app, create(EMAIL)).await.unwrap();
    let log = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    assert!(!log.is_empty(), "the capture saw the service's own spans");
    let mut secrets = vec![EMAIL.to_owned(), "wsetup_".to_owned(), "wpr_".to_owned()];
    for text in std::iter::once(&notice).chain(&rotated).chain(&created) {
        if let Some((_, rest)) = text.split_once("#token=") {
            secrets.push(
                rest.split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
                    .next()
                    .unwrap()
                    .to_owned(),
            );
        }
    }
    for secret in secrets {
        assert!(!log.contains(&secret), "the log holds {secret}");
    }
}
