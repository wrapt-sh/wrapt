//! The operator's test email through the composition root and a lane-local Mailpit (G4.5).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

#[cfg(feature = "bundled-plugins")]
#[path = "../mail/notification.rs"]
mod notification;

use std::time::Duration;

use support::{build_on, config, grant_platform_roles};
use wrapt_app::{ProcessRole, send_test_email};
use wrapt_core::Ctx;
use wrapt_jobs::Generation;
use wrapt_mail::testing::{Mailpit, fresh_recipient};
use wrapt_mail_api::EmailStatus;
use wrapt_testkit::TestDb;
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle, jobs_of_kind};

#[tokio::test]
async fn the_test_email_is_enqueued_and_delivered_to_mailpit() {
    let Some(mailpit) = Mailpit::require("the_test_email_is_enqueued_and_delivered_to_mailpit")
    else {
        return;
    };
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let smtp = mailpit.smtp_config();
    let port = smtp.port.to_string();
    let cfg = config(
        &test,
        &[
            ("WRAPT__MAIL__SMTP__HOST", &smtp.host),
            ("WRAPT__MAIL__SMTP__PORT", &port),
            ("WRAPT__MAIL__SMTP__TLS", "none"),
        ],
    );
    assert!(cfg.is_development());
    let t = build_on(test, cfg, ProcessRole::Worker, vec![]).await;
    let cx = Ctx::system("mail.test", t.clock.clone());
    t.app
        .jobs
        .sync(t.test.db(), &cx, Generation(1))
        .await
        .unwrap();
    t.app.startup_checks(None).await.unwrap();

    let recipient = fresh_recipient();
    let id = send_test_email(&t.app, &recipient).await.unwrap();
    assert_eq!(
        t.app
            .platform
            .mail
            .sender()
            .get(&cx, id)
            .await
            .unwrap()
            .status,
        EmailStatus::Pending
    );
    let report = drain_until_idle(
        &t.app.jobs,
        t.test.db(),
        DrainOptions::new()
            .with_clock(t.clock.clone())
            .with_guard(std::sync::Arc::new(t.app.actor_guard())),
    )
    .await
    .unwrap();
    assert_eq!(report.by_kind.get("mail.send"), Some(&1));
    assert_eq!(report.discarded, 0);
    assert!(report.pending.is_empty());
    assert_eq!(
        t.app
            .platform
            .mail
            .sender()
            .get(&cx, id)
            .await
            .unwrap()
            .status,
        EmailStatus::Sent
    );

    let messages = mailpit
        .wait_for_to(&recipient, 1, Duration::from_secs(5))
        .await;
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].subject, "Wrapt test email");
    let message = mailpit.message(&messages[0].id).await;
    assert_eq!(message.to, [(String::new(), recipient)]);
    assert_eq!(message.from_address, "wrapt@wrapt.example");
    assert!(
        message
            .html
            .contains(&format!("href=\"{}\"", t.app.platform.http.app_origin))
    );
    assert!(message.text.contains("wrapt-server send-test-email"));
}

#[tokio::test]
async fn disabled_mail_returns_the_one_line_hint_and_stores_nothing() {
    let test = TestDb::new().await.unwrap();
    let cfg = config(&test, &[("WRAPT__MAIL__TRANSPORT", "disabled")]);
    let t = build_on(test, cfg, ProcessRole::Worker, vec![]).await;
    let error = send_test_email(&t.app, &fresh_recipient())
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "mail is disabled: set [mail] transport = \"smtp\" (config/development.toml sends to Mailpit at http://localhost:8025)"
    );
    assert_eq!(error.to_string().lines().count(), 1);
    let messages: i64 = sqlx::query_scalar("SELECT count(*) FROM mail.message")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(messages, 0);
    assert!(
        jobs_of_kind(&t.app.jobs, t.test.db(), "mail.send")
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn an_invalid_test_recipient_names_the_field_without_echoing_the_value() {
    let test = TestDb::new().await.unwrap();
    let cfg = config(&test, &[]);
    let t = build_on(test, cfg, ProcessRole::Worker, vec![]).await;
    let recipient = "private-invalid-recipient";
    let error = send_test_email(&t.app, recipient).await.unwrap_err();
    assert!(error.to_string().contains("address"), "{error}");
    assert!(!format!("{error} {error:?}").contains(recipient));
    assert!(
        jobs_of_kind(&t.app.jobs, t.test.db(), "mail.send")
            .await
            .unwrap()
            .is_empty()
    );
}
