//! The wire strings of the shell's closed sets are ADR-0090's, exactly ("Names and states").

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::str::FromStr;

use serde::Serialize;
use serde::de::DeserializeOwned;
use wrapt_shell_api::{Channel, InboxClass, ItemState, Lifecycle, PrimaryAction, Severity};

/// Checks one closed set: every value's `as_str`, `Display`, `FromStr`, serde and `ALL`.
fn check<T>(expected: &[(T, &str)], all: &[T])
where
    T: Copy
        + PartialEq
        + std::fmt::Debug
        + std::fmt::Display
        + FromStr
        + Serialize
        + DeserializeOwned,
    <T as FromStr>::Err: std::fmt::Debug,
{
    assert_eq!(all.len(), expected.len());
    for (value, wire) in expected {
        assert!(all.contains(value), "{value:?} is in ALL");
        assert_eq!(value.to_string(), *wire);
        assert_eq!(T::from_str(wire).unwrap(), *value);
        assert_eq!(
            serde_json::to_value(value).unwrap(),
            serde_json::json!(wire)
        );
        assert_eq!(
            serde_json::from_value::<T>(serde_json::json!(wire)).unwrap(),
            *value
        );
    }
    for bad in ["", "unknown", "Open", " open", "open ", "in-app"] {
        // `open`, `info`... are valid for some sets; only reject what is not a wire string
        if expected.iter().any(|(_, w)| *w == bad) {
            continue;
        }
        assert!(T::from_str(bad).is_err(), "{bad:?} must be refused");
        assert!(serde_json::from_value::<T>(serde_json::json!(bad)).is_err());
    }
    assert!(serde_json::from_value::<T>(serde_json::json!(1)).is_err());
}

#[test]
fn inbox_classes() {
    check(
        &[
            (InboxClass::Assignment, "assignment"),
            (InboxClass::Mention, "mention"),
            (InboxClass::ReviewRequest, "review_request"),
            (InboxClass::ActionItem, "action_item"),
            (InboxClass::DecisionDue, "decision_due"),
            (InboxClass::Alert, "alert"),
        ],
        InboxClass::ALL,
    );
}

#[test]
fn severities() {
    check(
        &[
            (Severity::Info, "info"),
            (Severity::Warn, "warn"),
            (Severity::Bad, "bad"),
        ],
        Severity::ALL,
    );
}

#[test]
fn lifecycles() {
    check(
        &[
            (Lifecycle::Event, "event"),
            (Lifecycle::Condition, "condition"),
        ],
        Lifecycle::ALL,
    );
}

#[test]
fn item_states() {
    check(
        &[
            (ItemState::Open, "open"),
            (ItemState::Snoozed, "snoozed"),
            (ItemState::Done, "done"),
            (ItemState::Resolved, "resolved"),
        ],
        ItemState::ALL,
    );
}

#[test]
fn channels() {
    check(
        &[
            (Channel::InApp, "in_app"),
            (Channel::EmailImmediate, "email_immediate"),
            (Channel::EmailDigest, "email_digest"),
            (Channel::Push, "push"),
            (Channel::Slack, "slack"),
        ],
        Channel::ALL,
    );
}

#[test]
fn primary_actions() {
    check(
        &[
            (PrimaryAction::Open, "open"),
            (PrimaryAction::Review, "review"),
            (PrimaryAction::Reply, "reply"),
            (PrimaryAction::CreateTask, "create_task"),
            (PrimaryAction::Custom, "custom"),
        ],
        PrimaryAction::ALL,
    );
}

#[test]
fn the_parse_error_names_the_set_and_the_value() {
    let e = InboxClass::from_str("notice").unwrap_err();
    let text = e.to_string();
    assert!(
        text.contains("inbox class") && text.contains("notice"),
        "{text}"
    );
    assert_eq!(
        wrapt_core::HasErrorCode::error_code(&e),
        wrapt_core::ErrorCode::ValidationFailed
    );
}

#[test]
fn the_closed_sets_are_json_schema_and_openapi_schemas() {
    fn schema<T: schemars::JsonSchema + utoipa::ToSchema>() -> serde_json::Value {
        serde_json::to_value(schemars::schema_for!(T)).unwrap()
    }
    let s = schema::<Channel>();
    let text = s.to_string();
    for wire in ["in_app", "email_immediate", "email_digest", "push", "slack"] {
        assert!(text.contains(wire), "{text}");
    }
    let _ = schema::<InboxClass>();
    let _ = schema::<Severity>();
    let _ = schema::<Lifecycle>();
    let _ = schema::<ItemState>();
    let _ = schema::<PrimaryAction>();
}
