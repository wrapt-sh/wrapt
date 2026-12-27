//! Configuration rules and secret redaction (D7).
#![allow(clippy::unwrap_used)]

use std::time::Duration;

use garde::Validate;
use rstest::rstest;
use serde_json::{Value, json};
use wrapt_mail::{MailConfig, TlsMode, TransportKind};

fn example() -> Value {
    json!({
        "transport": "smtp",
        "from": "Wrapt <wrapt@wrapt.example>",
        "retention_days": 90,
        "smtp": {"host": "127.0.0.1", "port": 1025, "tls": "none", "timeout_secs": 20}
    })
}

#[test]
fn d7_example_parses_and_validates_in_development() {
    let config: MailConfig = serde_json::from_value(example()).unwrap();
    assert_eq!(config.transport, TransportKind::Smtp);
    assert!(config.is_enabled());
    assert!(config.validate().is_ok());
    assert!(config.check(true).is_empty());
    assert_eq!(config.attempt_budget(), Duration::from_secs(20));
    let from = config.from_mailbox().unwrap().unwrap();
    assert_eq!(from.address(), "wrapt@wrapt.example");
    assert_eq!(from.name(), Some("Wrapt"));
}

#[test]
fn absent_section_and_empty_section_are_disabled() {
    for config in [
        MailConfig::default(),
        serde_json::from_value(json!({})).unwrap(),
    ] {
        assert!(!config.is_enabled());
        assert_eq!(config.transport, TransportKind::Disabled);
        assert_eq!(config.retention_days, 90);
        assert_eq!(config.attempt_budget(), Duration::from_secs(20));
        assert!(config.from_mailbox().unwrap().is_none());
        assert!(config.validate().is_ok());
        assert!(config.check(false).is_empty());
    }
}

#[test]
fn smtp_defaults_are_starttls_587_and_twenty_seconds() {
    let config: MailConfig = serde_json::from_value(json!({
        "transport": "smtp", "from": "wrapt@wrapt.example", "smtp": {"host": "smtp.wrapt.example"}
    }))
    .unwrap();
    assert!(config.validate().is_ok());
    assert!(config.check(false).is_empty());
    let smtp = config.smtp.as_ref().unwrap();
    assert_eq!(smtp.port, 587);
    assert_eq!(smtp.tls, TlsMode::Starttls);
    assert_eq!(smtp.timeout_secs, 20);
    assert_eq!(config.from_mailbox().unwrap().unwrap().name(), None);
}

#[rstest]
#[case(json!({"transport":"smtp", "from":"wrapt@wrapt.example"}), "mail.smtp")]
#[case(json!({"transport":"smtp", "smtp":{"host":"smtp.wrapt.example"}}), "mail.from")]
#[case(json!({"from":"not a mailbox"}), "mail.from")]
#[case(json!({"from":"a@wrapt.example\r\nBcc: b@wrapt.example"}), "mail.from")]
#[case(json!({"smtp":{"host":"smtp.wrapt.example", "username":"sender"}}), "mail.smtp.password")]
#[case(json!({"smtp":{"host":"smtp.wrapt.example", "password":"fictional-password"}}), "mail.smtp.username")]
fn cross_field_failures_name_the_field(#[case] input: Value, #[case] field: &str) {
    let config: MailConfig = serde_json::from_value(input).unwrap();
    let errors = config.check(true);
    assert!(errors.iter().any(|e| e.starts_with(field)), "{errors:?}");
}

#[test]
fn plaintext_is_development_only_and_never_accepts_credentials() {
    let mut value = example();
    let config: MailConfig = serde_json::from_value(value.clone()).unwrap();
    assert!(
        config
            .check(false)
            .iter()
            .any(|e| e.starts_with("mail.smtp.tls:"))
    );
    value["smtp"]["username"] = json!("sender");
    value["smtp"]["password"] = json!("fictional-password");
    let config: MailConfig = serde_json::from_value(value).unwrap();
    for development in [true, false] {
        assert!(
            config
                .check(development)
                .iter()
                .any(|e| e.starts_with("mail.smtp.tls:"))
        );
    }
}

#[rstest]
#[case("timeout_secs", 0)]
#[case("timeout_secs", 31)]
#[case("port", 0)]
fn invalid_smtp_ranges_fail_garde(#[case] field: &str, #[case] value: u64) {
    let mut input = example();
    input["smtp"][field] = json!(value);
    let config: MailConfig = serde_json::from_value(input).unwrap();
    let error = config.validate().unwrap_err().to_string();
    assert!(error.contains(field), "{error}");
}

#[rstest]
#[case(0)]
#[case(3651)]
fn invalid_retention_fails_garde(#[case] value: u32) {
    let mut input = example();
    input["retention_days"] = json!(value);
    let config: MailConfig = serde_json::from_value(input).unwrap();
    assert!(
        config
            .validate()
            .unwrap_err()
            .to_string()
            .contains("retention_days")
    );
}

#[test]
fn host_and_username_lengths_are_validated() {
    for (field, value) in [("host", ""), ("username", "")] {
        let mut input = example();
        input["smtp"][field] = json!(value);
        let config: MailConfig = serde_json::from_value(input).unwrap();
        assert!(config.validate().unwrap_err().to_string().contains(field));
    }
}

#[test]
fn unknown_keys_are_rejected_in_both_sections() {
    for input in [
        json!({"retention":90}),
        json!({"smtp":{"host":"smtp.wrapt.example", "timeuot_secs":20}}),
    ] {
        assert!(serde_json::from_value::<MailConfig>(input).is_err());
    }
}

#[test]
fn passwords_are_redacted_in_debug_and_serialisation() {
    let config: MailConfig = serde_json::from_value(json!({
        "smtp":{"host":"smtp.wrapt.example", "username":"sender", "password":"fictional-password"}
    }))
    .unwrap();
    for output in [
        format!("{config:?}"),
        serde_json::to_string(&config).unwrap(),
    ] {
        assert!(!output.contains("fictional-password"));
        assert!(output.contains("[redacted]"));
    }
}

fn ses_example() -> Value {
    json!({
        "transport": "ses",
        "from": "Wrapt <wrapt@wrapt.example>",
        "ses": {
            "role_arn": "arn:aws:iam::000000000000:role/fictional-sender",
            "session_tags": {"app": "harness"},
            "configuration_set": "harness"
        }
    })
}

#[test]
fn ses_defaults_to_us_east_2_and_validates_in_production() {
    let config: MailConfig = serde_json::from_value(ses_example()).unwrap();
    assert_eq!(config.transport, TransportKind::Ses);
    assert!(config.is_enabled());
    assert!(config.validate().is_ok());
    assert!(config.check(false).is_empty(), "{:?}", config.check(false));
    let ses = config.ses.as_ref().unwrap();
    assert_eq!(ses.region, "us-east-2");
    assert_eq!(ses.session_name, "wrapt-mail");
    assert_eq!(ses.timeout_secs, 20);
    assert_eq!(
        ses.session_tags.get("app").map(String::as_str),
        Some("harness")
    );
    assert_eq!(config.attempt_budget(), Duration::from_secs(20));
}

#[test]
fn ses_ignores_an_unused_plaintext_smtp_section_outside_development() {
    let mut value = ses_example();
    value["smtp"] = json!({"host": "127.0.0.1", "tls": "none", "timeout_secs": 5});
    value["ses"]["timeout_secs"] = json!(12);
    let config: MailConfig = serde_json::from_value(value).unwrap();
    assert!(config.check(false).is_empty(), "{:?}", config.check(false));
    assert_eq!(config.attempt_budget(), Duration::from_secs(12));
}

#[rstest]
#[case(json!({"transport":"ses", "from":"wrapt@wrapt.example"}), "mail.ses:")]
#[case(json!({"transport":"ses", "ses":{}}), "mail.from")]
#[case(json!({"transport":"ses", "from":"wrapt@wrapt.example", "ses":{"role_arn":"fictional-sender-role-name"}}), "mail.ses.role_arn")]
#[case(json!({"transport":"ses", "from":"wrapt@wrapt.example", "ses":{"session_name":"wrapt mail"}}), "mail.ses.session_name")]
#[case(json!({"transport":"ses", "from":"wrapt@wrapt.example", "ses":{"session_tags":{"app":"harness"}}}), "mail.ses.session_tags")]
#[case(json!({"transport":"ses", "from":"wrapt@wrapt.example", "ses":{"role_arn":"arn:aws:iam::000000000000:role/fictional-sender", "session_tags":{"":"empty-key"}}}), "mail.ses.session_tags")]
fn ses_cross_field_failures_name_the_field(#[case] input: Value, #[case] field: &str) {
    let config: MailConfig = serde_json::from_value(input).unwrap();
    let errors = config.check(false);
    assert!(errors.iter().any(|e| e.starts_with(field)), "{errors:?}");
}

#[test]
fn ses_ranges_and_unknown_keys_are_rejected() {
    let mut value = ses_example();
    value["ses"]["timeout_secs"] = json!(31);
    let config: MailConfig = serde_json::from_value(value).unwrap();
    assert!(
        config
            .validate()
            .unwrap_err()
            .to_string()
            .contains("timeout_secs")
    );
    let mut value = ses_example();
    value["ses"]["role"] = json!("arn:aws:iam::000000000000:role/fictional-sender");
    assert!(serde_json::from_value::<MailConfig>(value).is_err());
}
