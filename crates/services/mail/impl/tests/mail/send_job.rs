//! G3.2, 3, 6–8, 11, 12: queued attempts and content-free outcomes.
#![allow(clippy::unwrap_used)]
use crate::g3;

use crate::support::smtp_server::{Dialogue, Reply, SmtpServer};
use g3::*;
use serde_json::json;
use std::{sync::Arc, time::Duration};
use wrapt_mail::testing::{Mailpit, ScriptedTransport, fresh_recipient};
use wrapt_mail::{MAX_SEND_ATTEMPTS, Mail, MailConfig, SmtpTransport};
use wrapt_mail_api::{EmailError, EmailSender, EmailStatus, Mailbox, codes};
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle, jobs_of_kind};

#[tokio::test]
async fn queued_mailpit_delivery_and_rerun_send_one_message_and_clear_content() {
    let Some(pit) =
        Mailpit::require("queued_mailpit_delivery_and_rerun_send_one_message_and_clear_content")
    else {
        return;
    };
    let smtp = SmtpTransport::new(
        &pit.smtp_config(),
        Mailbox::new("wrapt@wrapt.example", None).unwrap(),
    )
    .unwrap();
    let e = env(Arc::new(smtp)).await;
    let recipient = fresh_recipient();
    let mut input = message("mailpit.queued");
    input.to = Mailbox::new(&recipient, None).unwrap();
    let receipt = e.mail.enqueue(&e.cx, input).await.unwrap();
    assert_eq!(drain(&e).await.completed, 1);
    let messages = pit.wait_for_to(&recipient, 1, Duration::from_secs(5)).await;
    assert_eq!(messages.len(), 1);
    assert_eq!(
        messages[0].message_id,
        format!("{}@wrapt.example", receipt.id)
    );
    let row = row(&e.test, receipt.id).await;
    assert_eq!(row.status, "sent");
    assert_eq!(row.provider.as_deref(), Some(messages[0].id.as_str()));
    assert_cleared(&row);
    duplicate(&e, receipt.id).await;
    assert_eq!(drain(&e).await.completed, 1);
    assert_eq!(pit.search_to(&recipient).await.len(), 1);
    assert_eq!(
        pit.search_message_id(&format!("{}@wrapt.example", receipt.id))
            .await
            .len(),
        1
    );
}

#[tokio::test]
async fn rerunning_a_sent_job_does_not_call_the_transport() {
    let transport = Arc::new(ScriptedTransport::new(vec![accepted()]));
    let e = env(transport.clone()).await;
    let receipt = e.mail.enqueue(&e.cx, message("rerun")).await.unwrap();
    drain(&e).await;
    duplicate(&e, receipt.id).await;
    assert_eq!(drain(&e).await.completed, 1);
    assert_eq!(transport.calls(), 1);
    let receipt = e.mail.enqueue(&e.cx, message("rerun")).await.unwrap();
    assert!(!receipt.created);
    assert_eq!(receipt.status, EmailStatus::Sent);
}

#[tokio::test]
async fn transient_retries_record_codes_and_advance_the_clock_before_success() {
    let transport = Arc::new(ScriptedTransport::new(vec![
        transient(),
        transient(),
        accepted(),
    ]));
    let e = env(transport.clone()).await;
    let id = e.mail.enqueue(&e.cx, message("retries")).await.unwrap().id;
    let start = now(&e);
    let first = once(&e).await;
    assert_eq!(first.retried, 1);
    let row = row(&e.test, id).await;
    assert_eq!(
        (
            row.status.as_str(),
            row.attempts,
            row.error.as_deref(),
            row.smtp.as_deref()
        ),
        ("pending", 1, Some(codes::SMTP_TRANSIENT), Some("450 4.2.1"))
    );
    let rest = drain(&e).await;
    assert_eq!((rest.retried, rest.completed), (1, 1));
    assert!(now(&e) >= plus(start, 24));
    assert_eq!(transport.calls(), 3);
    let view = e.mail.get(&e.cx, id).await.unwrap();
    assert_eq!((view.status, view.attempts), (EmailStatus::Sent, 3));
    // Successful delivery clears old error metadata.
    assert_eq!((view.error_code, view.smtp_status), (None, None));
    assert_cleared(&g3::row(&e.test, id).await);
}

#[tokio::test]
async fn ten_transient_queued_attempts_fail_the_message_and_discard_the_job() {
    let transport = Arc::new(ScriptedTransport::new(vec![transient()]));
    let e = env(transport.clone()).await;
    let id = e
        .mail
        .enqueue(&e.cx, message("exhausted"))
        .await
        .unwrap()
        .id;
    let report = drain(&e).await;
    assert_eq!(report.discarded, 1);
    assert_eq!(
        transport.calls(),
        usize::try_from(MAX_SEND_ATTEMPTS).unwrap()
    );
    let row = row(&e.test, id).await;
    assert_eq!(
        (row.status.as_str(), row.error.as_deref()),
        ("failed", Some(codes::ATTEMPTS_EXHAUSTED))
    );
    assert_cleared(&row);
    let jobs = jobs_of_kind(&e.jobs, &e.db, "mail.send").await.unwrap();
    assert_eq!(jobs[0].state, wrapt_jobs::JobState::Discarded);
    assert_eq!(jobs[0].attempt, 10);
}

#[tokio::test]
async fn permanent_queued_failure_keeps_only_code_and_numeric_smtp_status() {
    let transport = Arc::new(ScriptedTransport::new(vec![permanent()]));
    let e = env(transport.clone()).await;
    let id = e
        .mail
        .enqueue(&e.cx, message("permanent"))
        .await
        .unwrap()
        .id;
    assert_eq!(drain(&e).await.discarded, 1);
    assert_eq!(transport.calls(), 1);
    let row = row(&e.test, id).await;
    assert_eq!(
        (
            row.status.as_str(),
            row.attempts,
            row.error.as_deref(),
            row.smtp.as_deref()
        ),
        ("failed", 1, Some(codes::SMTP_REJECTED), Some("550 5.1.1"))
    );
    assert_cleared(&row);
    let jobs = jobs_of_kind(&e.jobs, &e.db, "mail.send").await.unwrap();
    assert_eq!(jobs[0].errors[0]["code"], "permanent");
}

#[tokio::test]
async fn disabled_core_fails_an_existing_message_and_bad_args_are_permanent() {
    let transport = Arc::new(ScriptedTransport::new(vec![]));
    let e = env(transport.clone()).await;
    let id = e
        .mail
        .enqueue(&e.cx, message("disabled.core"))
        .await
        .unwrap()
        .id;
    let disabled = Mail::new(e.db.clone(), e.clock.clone(), MailConfig::default(), None).unwrap();
    let jobs = builder(&disabled, e.clock.clone()).build().unwrap();
    sync(&jobs, &e.db, &e.clock).await;
    let report = drain_until_idle(
        &jobs,
        &e.db,
        DrainOptions::new().with_clock(e.clock.clone()),
    )
    .await
    .unwrap();
    assert_eq!(report.discarded, 1);
    let row = row(&e.test, id).await;
    assert_eq!(row.error.as_deref(), Some(codes::MAIL_DISABLED));
    assert_cleared(&row);
    assert_eq!(transport.calls(), 0);
    draft(
        &e,
        "mail.send",
        json!({"message_id": "sensitive@wrapt.example"}),
    )
    .await;
    assert_eq!(drain(&e).await.discarded, 1);
    let jobs = jobs_of_kind(&e.jobs, &e.db, "mail.send").await.unwrap();
    assert!(!jobs[0].errors[0]["message"].as_str().unwrap().contains('@'));
    assert!(
        !jobs[0].errors[0]["message"]
            .as_str()
            .unwrap()
            .contains("sensitive")
    );
    assert!(
        jobs[0].errors[0]["message"]
            .as_str()
            .unwrap()
            .contains("mail.send")
    );
}

#[tokio::test]
async fn smtp_reply_text_never_reaches_rows_views_job_errors_or_returned_errors() {
    for (reply, code, status) in [
        (
            "450 4.2.1 <t-x@wrapt.example> mailbox busy",
            codes::SMTP_TRANSIENT,
            "450 4.2.1",
        ),
        (
            "550 5.1.1 <t-x@wrapt.example>: Recipient address rejected",
            codes::SMTP_REJECTED,
            "550 5.1.1",
        ),
    ] {
        let server = SmtpServer::start(vec![Dialogue {
            recipient: Reply::Line(reply),
            ..Dialogue::default()
        }])
        .await;
        let mut cfg = config();
        cfg.smtp.as_mut().unwrap().port = server.address.port();
        let smtp = SmtpTransport::new(
            cfg.smtp.as_ref().unwrap(),
            cfg.from_mailbox().unwrap().unwrap(),
        )
        .unwrap();
        let e = env(Arc::new(smtp)).await;
        let id = e
            .mail
            .enqueue(&e.cx, message("redaction.queued"))
            .await
            .unwrap()
            .id;
        once(&e).await;
        let err = e
            .mail
            .send(&e.cx, message("redaction.direct"))
            .await
            .unwrap_err();
        assert_eq!(
            err,
            if code == codes::SMTP_TRANSIENT {
                EmailError::Transient { code }
            } else {
                EmailError::Rejected { code }
            }
        );
        let row = row(&e.test, id).await;
        assert_eq!(row.recipient, "maya@wrapt.example");
        assert_eq!(row.error.as_deref(), Some(code));
        assert_eq!(row.smtp.as_deref(), Some(status));
        let view = e.mail.get(&e.cx, id).await.unwrap();
        let jobs = jobs_of_kind(&e.jobs, &e.db, "mail.send").await.unwrap();
        let values = format!(
            "{:?} {:?} {:?} {view:?} {:?} {err:?} {err}",
            row.error, row.smtp, row.provider, jobs[0].errors
        );
        // The closed code smtp_rejected and EmailError's fixed description contain
        // "rejected"; SMTP prose beyond those fixed strings must never survive.
        for secret in [
            "@",
            "mailbox",
            "busy",
            "Recipient",
            "address",
            "Recipient address rejected",
        ] {
            assert!(!values.contains(secret), "reply text leaked: {values}");
        }
    }
    // Even a success reply with an invalid provider token is redacted at the seam.
    let server = SmtpServer::start(vec![Dialogue {
        data: Reply::Line("250 Ok: queued as <t-x@wrapt.example>"),
        ..Dialogue::default()
    }])
    .await;
    let mut cfg = config();
    cfg.smtp.as_mut().unwrap().port = server.address.port();
    let smtp = SmtpTransport::new(
        cfg.smtp.as_ref().unwrap(),
        cfg.from_mailbox().unwrap().unwrap(),
    )
    .unwrap();
    let e = env(Arc::new(smtp)).await;
    let delivery = e
        .mail
        .send(&e.cx, message("redaction.success"))
        .await
        .unwrap();
    assert!(delivery.provider_message_id.is_none());
    assert!(row(&e.test, delivery.id).await.provider.is_none());
}
