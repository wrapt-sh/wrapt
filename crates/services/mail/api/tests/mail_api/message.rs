//! The mail contract validates inputs and keeps personal data out of diagnostics.
#![allow(clippy::unwrap_used)]

use std::time::Duration;

use wrapt_core::error::{ErrorCode, HasErrorCode};
use wrapt_mail_api::{
    Delivered, Delivery, EmailError, EmailId, EmailMessage, EmailReceipt, EmailSender, EmailStatus,
    EmailTemplate, EmailView, Html, Mailbox, SERVICE, codes, html,
};

fn mailbox() -> Mailbox {
    Mailbox::new("maya@wrapt.example", Some("Maya Lind")).unwrap()
}

fn message() -> EmailMessage {
    EmailMessage::new(
        mailbox(),
        "Your task".into(),
        "Task body".into(),
        None,
        "mail.test".into(),
        "test:1".into(),
    )
    .unwrap()
}

fn assert_invalid(result: Result<(), EmailError>, expected_field: &str, refused: &str) {
    let error = result.unwrap_err();
    assert!(
        matches!(error, EmailError::Invalid { field, rule } if field == expected_field && !rule.is_empty()),
        "{error:?}"
    );
    let display = error.to_string();
    assert!(display.contains(expected_field));
    if !refused.is_empty() {
        assert!(!display.contains(refused), "{display}");
    }
    assert!(!display.contains('@'));
}

fn assert_message_invalid(message: EmailMessage, field: &str, refused: &str) {
    assert_invalid(message.validate(), field, refused);
    assert_invalid(
        EmailMessage::new(
            message.to,
            message.subject,
            message.text,
            message.html,
            message.template,
            message.idempotency_key,
        )
        .map(drop),
        field,
        refused,
    );
}

#[test]
fn mailbox_accepts_valid_values_and_preserves_them() {
    assert_eq!(mailbox().address(), "maya@wrapt.example");
    assert_eq!(mailbox().name(), Some("Maya Lind"));
    assert_eq!(
        Mailbox::new("maya@wrapt.example", None).unwrap().name(),
        None
    );
    assert_eq!(
        Mailbox::new("maya@wrapt.example", Some(" Maya Lind "))
            .unwrap()
            .name(),
        Some(" Maya Lind ")
    );
    assert!(Mailbox::new("a@b", None).is_ok());
    let longest = format!("{}@{}", "é".repeat(64), "a".repeat(189));
    let name = "🦀".repeat(100);
    let mailbox = Mailbox::new(&longest, Some(&name)).unwrap();
    assert_eq!(mailbox.address(), longest);
    assert_eq!(mailbox.name(), Some(name.as_str()));
}

#[test]
fn mailbox_refuses_invalid_addresses_and_names_without_echoing_them() {
    for address in [
        "".into(),
        "a@".into(),
        "maya.wrapt.example".into(),
        "maya@@wrapt.example".into(),
        "@wrapt.example".into(),
        "maya@".into(),
        format!("{}@wrapt.example", "a".repeat(65)),
        format!("maya@{}", "a".repeat(250)),
        "maya lind@wrapt.example".into(),
        "maya\t@wrapt.example".into(),
        "maya\0@wrapt.example".into(),
        "maya\n@wrapt.example".into(),
        "maya\u{7f}@wrapt.example".into(),
        "maya\u{a0}@wrapt.example".into(),
        " maya@wrapt.example".into(),
        "maya@wrapt.example ".into(),
    ] {
        assert_invalid(Mailbox::new(&address, None).map(drop), "address", &address);
    }
    for name in [
        "Maya\rLind".into(),
        "Maya\nLind".into(),
        "Maya\tLind".into(),
        "Maya\0Lind".into(),
        "é".repeat(101),
    ] {
        assert_invalid(
            Mailbox::new("maya@wrapt.example", Some(&name)).map(drop),
            "name",
            &name,
        );
    }
}

#[test]
fn message_refuses_invalid_subjects_and_body_sizes() {
    for subject in [
        "".into(),
        "Hello\rMaya".into(),
        "Hello\nMaya".into(),
        "Hello\tMaya".into(),
        "é".repeat(256),
    ] {
        let mut message = message();
        message.subject = subject.clone();
        assert_message_invalid(message, "subject", &subject);
    }
    for text in [String::new(), "é".repeat(128 * 1024 + 1)] {
        let mut message = message();
        message.text = text.clone();
        assert_message_invalid(message, "text", &text);
    }
    let mut message = message();
    let html = "é".repeat(256 * 1024 + 1);
    message.html = Some(Html::escape(&html));
    assert_message_invalid(message, "html", &html);
}

#[test]
fn message_refuses_invalid_template_ids_and_keys() {
    for template in [
        "Mail.test".into(),
        "mail".into(),
        "mail.".into(),
        ".test".into(),
        "mail test".into(),
        "mail.Test".into(),
        "mail.1test".into(),
        "mail.test-value".into(),
        "mail/t.test".into(),
        "mail.é".into(),
        format!("mail.{}", "a".repeat(96)),
    ] {
        let mut message = message();
        message.template = template.clone();
        assert_message_invalid(message, "template", &template);
    }
    for key in [
        String::new(),
        "a".repeat(201),
        "key with space".into(),
        "key:é".into(),
        "key:\0".into(),
        "key:\u{7f}".into(),
        "key:\t".into(),
    ] {
        let mut message = message();
        message.idempotency_key = key.clone();
        assert_message_invalid(message, "idempotency_key", &key);
    }
}

#[test]
fn message_accepts_exact_limits_and_the_full_template_grammar() {
    let message = EmailMessage::new(
        mailbox(),
        "é".repeat(255),
        "é".repeat(128 * 1024),
        Some(Html::escape(&"é".repeat(256 * 1024))),
        format!("mail.{}", "a".repeat(95)),
        "!~".repeat(100),
    )
    .unwrap();
    assert!(message.validate().is_ok());
    for template in ["a.b", "mail.test_v2.daily", "m1_.t0_.."] {
        let mut message = message.clone();
        message.template = template.into();
        assert!(message.validate().is_ok(), "{template}");
    }
}

struct TestTemplate<'a> {
    title: &'a str,
    detail: &'a str,
}

impl EmailTemplate for TestTemplate<'_> {
    const ID: &'static str = "mail.test";

    fn subject(&self) -> String {
        self.detail.into()
    }
    fn text(&self) -> String {
        format!("{} {}", self.title, self.detail)
    }
    fn html(&self) -> Html {
        html!["<p>", self.title, " ", self.detail, "</p>"]
    }
}

#[test]
fn from_template_escapes_html_and_preserves_plain_text() {
    let template = TestTemplate {
        title: "<script>alert(\"x\")</script>",
        detail: "\"quotes\"",
    };
    let message = EmailMessage::from_template(mailbox(), &template, "template:1").unwrap();
    assert_eq!(message.template, TestTemplate::ID);
    assert_eq!(message.subject, "\"quotes\"");
    assert_eq!(message.text, "<script>alert(\"x\")</script> \"quotes\"");
    assert_eq!(
        message.html.unwrap().as_str(),
        "<p>&lt;script&gt;alert(&quot;x&quot;)&lt;/script&gt; &quot;quotes&quot;</p>"
    );
    let invalid = TestTemplate {
        title: "ok",
        detail: "Bad\r\nsubject",
    };
    assert_invalid(
        EmailMessage::from_template(mailbox(), &invalid, "template:2").map(drop),
        "subject",
        invalid.detail,
    );
}

#[test]
fn every_email_error_maps_to_its_platform_code() {
    for (error, code) in [
        (
            EmailError::Invalid {
                field: "subject",
                rule: "non_empty",
            },
            ErrorCode::ValidationFailed,
        ),
        (
            EmailError::IdempotencyKeyReused,
            ErrorCode::IdempotencyKeyReused,
        ),
        (
            EmailError::Transient {
                code: codes::TIMEOUT,
            },
            ErrorCode::ServiceUnavailable,
        ),
        (
            EmailError::InFlight {
                retry_after: Duration::from_secs(5),
            },
            ErrorCode::ServiceUnavailable,
        ),
        (
            EmailError::Rejected {
                code: codes::SMTP_REJECTED,
            },
            ErrorCode::ValidationFailed,
        ),
        (EmailError::Forbidden, ErrorCode::Forbidden),
        (EmailError::NotFound, ErrorCode::NotFound),
        (EmailError::Disabled, ErrorCode::ServiceUnavailable),
        (
            EmailError::Unavailable("jobs"),
            ErrorCode::ServiceUnavailable,
        ),
    ] {
        assert_eq!(error.error_code(), code);
        assert!(!error.to_string().contains('@'));
    }
}

#[test]
fn statuses_and_delivery_modes_round_trip_and_report_finality() {
    for (status, stored, finality) in [
        (EmailStatus::Pending, "pending", false),
        (EmailStatus::Sending, "sending", false),
        (EmailStatus::Sent, "sent", true),
        (EmailStatus::Failed, "failed", true),
    ] {
        assert_eq!(status.as_str(), stored);
        assert_eq!(EmailStatus::parse(stored), Some(status));
        assert_eq!(status.is_final(), finality);
    }
    for (delivery, stored) in [(Delivery::Direct, "direct"), (Delivery::Queued, "queued")] {
        assert_eq!(delivery.as_str(), stored);
        assert_eq!(Delivery::parse(stored), Some(delivery));
    }
    for unknown in ["nope", "", "SENT", " pending"] {
        assert_eq!(EmailStatus::parse(unknown), None);
        assert_eq!(Delivery::parse(unknown), None);
    }
}

#[test]
fn error_codes_are_a_closed_unique_list() {
    assert_eq!(
        codes::ALL,
        [
            codes::CONNECTION,
            codes::TLS,
            codes::TIMEOUT,
            codes::AUTH,
            codes::SMTP_TRANSIENT,
            codes::SMTP_REJECTED,
            codes::INVALID_MESSAGE,
            codes::ATTEMPTS_EXHAUSTED,
            codes::MAIL_DISABLED,
            codes::ABANDONED,
            codes::ERASED,
        ]
    );
    assert_eq!(
        codes::ALL,
        [
            "connection",
            "tls",
            "timeout",
            "auth",
            "smtp_transient",
            "smtp_rejected",
            "invalid_message",
            "attempts_exhausted",
            "mail_disabled",
            "abandoned",
            "erased"
        ]
    );
    for code in codes::ALL {
        assert!(codes::is_known(code));
    }
    for unknown in ["", "nope", "TIMEOUT", "timeout "] {
        assert!(!codes::is_known(unknown));
    }
    let unique: std::collections::HashSet<_> = codes::ALL.iter().collect();
    assert_eq!(unique.len(), codes::ALL.len());
}

#[test]
fn debug_redacts_personal_data_and_keeps_metadata_and_lengths() {
    let mut message = message();
    message.html = Some(Html::trusted("<p>Private HTML body</p>"));
    for debug in [format!("{message:?}"), format!("{:#?}", message.to)] {
        for sensitive in ["@", "Maya", "Your task", "Task body", "Private HTML body"] {
            assert!(!debug.contains(sensitive), "{debug}");
        }
    }
    let debug = format!("{message:?}");
    for metadata in [
        "mail.test",
        "test:1",
        "subject_len: 9",
        "text_len: 9",
        "html_len: Some(24)",
    ] {
        assert!(debug.contains(metadata), "{debug}");
    }
}

#[test]
fn delivery_dtos_and_sender_contract_are_available_at_the_crate_root() {
    fn assert_object_safe(_: Option<&dyn EmailSender>) {}
    assert_object_safe(None);
    assert_eq!(SERVICE, "mail");
    let id = EmailId::new();
    assert_eq!(id.to_string().parse::<EmailId>().unwrap(), id);
    let delivered = Delivered {
        id,
        provider_message_id: Some("queued_1".into()),
        created: true,
    };
    let receipt = EmailReceipt {
        id,
        status: EmailStatus::Pending,
        created: false,
    };
    let view = EmailView {
        id,
        template: "mail.test".into(),
        delivery: Delivery::Direct,
        status: EmailStatus::Sent,
        attempts: 1,
        provider_message_id: delivered.provider_message_id.clone(),
        error_code: None,
        smtp_status: None,
        created_at: "2026-10-24T12:00:00Z".parse().unwrap(),
        sent_at: Some("2026-10-24T12:00:01Z".parse().unwrap()),
        failed_at: None,
    };
    assert_eq!(delivered.id, receipt.id);
    assert_eq!(view.id, id);
    assert_eq!(view.clone(), view);
}
