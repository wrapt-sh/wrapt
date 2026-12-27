//! SMTP delivery, classification, cancellation and the Mailpit round trip.
#![allow(clippy::unwrap_used)]

use crate::support;

use std::time::{Duration, Instant};

use rstest::rstest;
use support::smtp_server::{Dialogue, Reply, SmtpServer};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use wrapt_mail::testing::{Mailpit, fresh_recipient};
use wrapt_mail::{OutgoingEmail, SmtpConfig, SmtpTransport, TlsMode, Transport, TransportError};
use wrapt_mail_api::{EmailId, Html, Mailbox, codes};

fn email() -> OutgoingEmail {
    OutgoingEmail {
        id: EmailId::new(),
        from: Mailbox::new("wrapt@wrapt.example", Some("Wrapt")).unwrap(),
        to: Mailbox::new(&fresh_recipient(), Some("Maya Example")).unwrap(),
        subject: "Grüße — test".to_owned(),
        text: "Hello from Wrapt.".to_owned(),
        html: Some(
            Html::trusted("<p>Hello from Wrapt.</p>")
                .as_str()
                .to_owned(),
        ),
    }
}

fn transport(port: u16, timeout_secs: u64) -> SmtpTransport {
    SmtpTransport::new(
        &SmtpConfig {
            host: "127.0.0.1".to_owned(),
            port,
            tls: TlsMode::None,
            username: None,
            password: None,
            timeout_secs,
        },
        Mailbox::new("wrapt@wrapt.example", Some("Wrapt")).unwrap(),
    )
    .unwrap()
}

fn assert_failure(error: &TransportError, transient: bool, code: &str, status: Option<&str>) {
    assert_eq!(error.is_transient(), transient, "{error:?}");
    assert_eq!(error.code(), code);
    assert_eq!(
        error.smtp_status().map(ToString::to_string).as_deref(),
        status
    );
    for text in [format!("{error:?}"), error.to_string()] {
        assert!(!text.contains('@'), "{text}");
        assert!(!text.contains(" rejected"), "{text}");
        assert!(!text.contains("mailbox busy"), "{text}");
        assert!(!text.contains("authentication failed"), "{text}");
    }
}

#[rstest]
#[case("250 2.0.0 Ok: queued as ABC123", Some("ABC123"))]
#[case("250 Ok: queued as <maya@wrapt.example>", None)]
#[case("250 Ok", None)]
#[tokio::test]
async fn successful_replies_keep_only_a_valid_provider_id(
    #[case] reply: &'static str,
    #[case] expected: Option<&str>,
) {
    let server = SmtpServer::start(vec![Dialogue {
        data: Reply::Line(reply),
        ..Dialogue::default()
    }])
    .await;
    let receipt = transport(server.address.port(), 2)
        .send(&email())
        .await
        .unwrap();
    assert_eq!(receipt.provider_message_id.as_deref(), expected);
}

#[tokio::test]
async fn accepted_data_does_not_wait_for_quit_reply() {
    let server = SmtpServer::start(vec![Dialogue {
        quit: Reply::Never,
        ..Dialogue::default()
    }])
    .await;
    let start = Instant::now();
    let result = transport(server.address.port(), 3).send(&email()).await;
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_millis(1500),
        "SMTP result took {elapsed:?}: {result:?}"
    );
    assert_eq!(
        result.unwrap().provider_message_id.as_deref(),
        Some("ABC123")
    );
}

#[rstest]
#[case::data_rejected(false, "554 5.7.1 rejected", false, codes::SMTP_REJECTED, "554 5.7.1")]
#[case::rcpt_rejected(
    true,
    "550 5.1.1 <t-x@wrapt.example>: Recipient address rejected",
    false,
    codes::SMTP_REJECTED,
    "550 5.1.1"
)]
#[case::rcpt_transient(
    true,
    "450 4.2.1 mailbox busy",
    true,
    codes::SMTP_TRANSIENT,
    "450 4.2.1"
)]
#[tokio::test]
async fn negative_reply_does_not_wait_for_quit_reply(
    #[case] at_rcpt: bool,
    #[case] reply: &'static str,
    #[case] transient: bool,
    #[case] code: &str,
    #[case] status: &str,
) {
    let mut script = Dialogue {
        quit: Reply::Never,
        ..Dialogue::default()
    };
    if at_rcpt {
        script.recipient = Reply::Line(reply);
    } else {
        script.data = Reply::Line(reply);
    }
    let server = SmtpServer::start(vec![script]).await;
    let start = Instant::now();
    let result = transport(server.address.port(), 3).send(&email()).await;
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_millis(1500),
        "SMTP result took {elapsed:?}: {result:?}"
    );
    assert_failure(&result.unwrap_err(), transient, code, Some(status));
}

#[tokio::test]
async fn successful_send_closes_with_quit() {
    let server = SmtpServer::start(vec![Dialogue::default()]).await;
    transport(server.address.port(), 3)
        .send(&email())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while server.quit_commands() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(server.quit_commands(), 1);
}

#[tokio::test]
async fn starttls_required_without_extension_never_sends_mail() {
    let server = SmtpServer::start(vec![Dialogue::default()]).await;
    let outgoing = email();
    let smtp = SmtpTransport::new(
        &SmtpConfig {
            host: "127.0.0.1".to_owned(),
            port: server.address.port(),
            tls: TlsMode::Starttls,
            username: None,
            password: None,
            timeout_secs: 3,
        },
        outgoing.from.clone(),
    )
    .unwrap();
    let error = smtp.send(&outgoing).await.unwrap_err();
    assert_eq!(server.mail_commands(), 0);
    assert_failure(&error, true, codes::TLS, None);
}

#[tokio::test]
async fn rcpt_450_is_transient_with_enhanced_status() {
    let server = SmtpServer::start(vec![Dialogue {
        recipient: Reply::Line("450 4.2.1 mailbox busy"),
        ..Dialogue::default()
    }])
    .await;
    let e = transport(server.address.port(), 2)
        .send(&email())
        .await
        .unwrap_err();
    assert_failure(&e, true, codes::SMTP_TRANSIENT, Some("450 4.2.1"));
}

#[tokio::test]
async fn closed_and_refused_connections_are_transient() {
    let server = SmtpServer::start(vec![Dialogue {
        close_after_greeting: true,
        ..Dialogue::default()
    }])
    .await;
    let e = transport(server.address.port(), 2)
        .send(&email())
        .await
        .unwrap_err();
    assert_failure(&e, true, codes::CONNECTION, None);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let e = transport(port, 2).send(&email()).await.unwrap_err();
    assert_failure(&e, true, codes::CONNECTION, None);
}

#[tokio::test]
async fn unanswered_data_expires_within_the_attempt_budget_plus_one_second() {
    let server = SmtpServer::start(vec![Dialogue {
        data: Reply::Never,
        ..Dialogue::default()
    }])
    .await;
    let start = Instant::now();
    let e = transport(server.address.port(), 1)
        .send(&email())
        .await
        .unwrap_err();
    assert_failure(&e, true, codes::TIMEOUT, None);
    assert!(start.elapsed() < Duration::from_secs(2));
}

#[rstest]
#[case(
    true,
    "550 5.1.1 <t-x@wrapt.example>: Recipient address rejected",
    "550 5.1.1"
)]
#[case(false, "554 5.7.1 rejected", "554 5.7.1")]
#[tokio::test]
async fn rejections_are_permanent_and_drop_reply_text(
    #[case] at_rcpt: bool,
    #[case] reply: &'static str,
    #[case] status: &str,
) {
    let mut script = Dialogue::default();
    if at_rcpt {
        script.recipient = Reply::Line(reply);
    } else {
        script.data = Reply::Line(reply);
    }
    let server = SmtpServer::start(vec![script]).await;
    let e = transport(server.address.port(), 2)
        .send(&email())
        .await
        .unwrap_err();
    assert_failure(&e, false, codes::SMTP_REJECTED, Some(status));
}

#[rstest]
#[case("530 5.7.0 authentication required", "530 5.7.0")]
#[case("534 5.7.9 mechanism too weak", "534 5.7.9")]
#[case("535 5.7.8 authentication failed", "535 5.7.8")]
#[case("538 5.7.11 encryption required", "538 5.7.11")]
#[tokio::test]
async fn authentication_replies_are_transient(#[case] reply: &'static str, #[case] status: &str) {
    let server = SmtpServer::start(vec![Dialogue {
        mail: Reply::Line(reply),
        ..Dialogue::default()
    }])
    .await;
    let e = transport(server.address.port(), 2)
        .send(&email())
        .await
        .unwrap_err();
    assert_failure(&e, true, codes::AUTH, Some(status));
}

#[rstest]
#[case(true)]
#[case(false)]
#[tokio::test]
async fn cancelled_exchange_never_reuses_its_connection(#[case] expire_budget: bool) {
    let gate = CancellationToken::new();
    let server = SmtpServer::start(vec![
        Dialogue {
            data: Reply::Held(gate.clone(), "250 2.0.0 Ok: queued as STALE"),
            ..Dialogue::default()
        },
        Dialogue {
            data: Reply::Line("554 5.7.1 rejected"),
            ..Dialogue::default()
        },
    ])
    .await;
    let smtp = transport(server.address.port(), 1);
    let first = email();
    let mut send = smtp.send(&first);
    tokio::select! {
        () = server.wait_for_data() => {}
        result = &mut send => panic!("send finished before the held DATA reply: {result:?}"),
    }
    if expire_budget {
        assert_failure(&send.await.unwrap_err(), true, codes::TIMEOUT, None);
    } else {
        drop(send);
    }
    // Let the old server exchange send its stale success while the next send runs.
    gate.cancel();
    let e = smtp.send(&email()).await.unwrap_err();
    assert_failure(&e, false, codes::SMTP_REJECTED, Some("554 5.7.1"));
    assert_eq!(server.connections(), 2);
}

#[tokio::test]
async fn mailpit_round_trip_preserves_headers_bodies_and_provider_id() {
    let Some(mailpit) =
        Mailpit::require("mailpit_round_trip_preserves_headers_bodies_and_provider_id")
    else {
        return;
    };
    let outgoing = email();
    let smtp = SmtpTransport::new(&mailpit.smtp_config(), outgoing.from.clone()).unwrap();
    let receipt = smtp.send(&outgoing).await.unwrap();
    let summaries = mailpit
        .wait_for_to(outgoing.to.address(), 1, Duration::from_secs(5))
        .await;
    assert_eq!(summaries.len(), 1);
    assert_eq!(
        receipt.provider_message_id.as_deref(),
        Some(summaries[0].id.as_str())
    );
    assert_eq!(summaries[0].subject, outgoing.subject);
    let expected_id = format!("{}@wrapt.example", outgoing.id);
    assert_eq!(summaries[0].message_id, expected_id);
    let message = mailpit.message(&summaries[0].id).await;
    assert_eq!(message.id, summaries[0].id);
    assert_eq!(message.message_id, expected_id);
    assert_eq!(message.from_address, outgoing.from.address());
    assert_eq!(
        message.to,
        vec![(
            outgoing.to.name().unwrap().to_owned(),
            outgoing.to.address().to_owned()
        )]
    );
    assert_eq!(message.subject, outgoing.subject);
    assert_eq!(message.text.trim_end(), outgoing.text);
    assert_eq!(message.html.trim_end(), outgoing.html.as_deref().unwrap());
    let by_id = mailpit.search_message_id(&expected_id).await;
    assert_eq!(by_id.len(), 1);
    assert_eq!(by_id[0].id, message.id);
}
