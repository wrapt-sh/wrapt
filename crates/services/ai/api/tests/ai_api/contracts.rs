#![allow(clippy::unwrap_used)]

use crate::common;

use std::collections::HashMap;
use std::time::Duration;

use rstest::rstest;
use serde_json::json;
use wrapt_ai_api::{
    AiError, BatchItem, BatchOriginals, Effort, Fallback, Lane, Model, OnTruncated, Output, Retry,
    RouteSpec, StopReason, ToolDef, ToolOutcome, valid_custom_id, valid_tool_name,
};
use wrapt_core::principal::DataClass;

use common::{ROUTE, input, provenance};

#[rstest]
#[case(Lane::Interactive, false)]
#[case(Lane::Pipeline, true)]
#[case(Lane::Bulk, true)]
fn a_const_route_is_valid_in_each_lane(#[case] lane: Lane, #[case] batchable: bool) {
    assert_eq!(
        RouteSpec {
            lane,
            batchable,
            ..ROUTE
        }
        .validate(),
        Ok(())
    );
}

#[test]
fn validation_refuses_every_d3_invalid_combination_and_collects_errors() {
    let cases = [
        (
            RouteSpec {
                id: "tasks",
                ..ROUTE
            },
            "id",
        ),
        (
            RouteSpec {
                max_tokens: 0,
                ..ROUTE
            },
            "max_tokens",
        ),
        (
            RouteSpec {
                max_tokens: 128_001,
                ..ROUTE
            },
            "max_tokens",
        ),
        (
            RouteSpec {
                on_truncated: OnTruncated::RetryOnce { max_tokens: 4_000 },
                ..ROUTE
            },
            "RetryOnce",
        ),
        (
            RouteSpec {
                on_truncated: OnTruncated::RetryOnce { max_tokens: 3_999 },
                ..ROUTE
            },
            "RetryOnce",
        ),
        (
            RouteSpec {
                on_truncated: OnTruncated::RetryOnce {
                    max_tokens: 128_001,
                },
                ..ROUTE
            },
            "RetryOnce",
        ),
        (
            RouteSpec {
                allowed_classes: &[DataClass::Secrets],
                ..ROUTE
            },
            "secrets",
        ),
        (
            RouteSpec {
                model: Model::Haiku5_5,
                ..ROUTE
            },
            "fallback",
        ),
        (
            RouteSpec {
                timeout: Duration::from_millis(999),
                ..ROUTE
            },
            "timeout",
        ),
        (
            RouteSpec {
                timeout: Duration::from_millis(3_600_001),
                ..ROUTE
            },
            "timeout",
        ),
        (
            RouteSpec {
                lane: Lane::Interactive,
                ..ROUTE
            },
            "batchable",
        ),
    ];
    for (route, field) in cases {
        let errors = route.validate().unwrap_err();
        assert!(
            errors.iter().any(|error| error.contains(field)),
            "{field}: {errors:?}"
        );
    }
    let errors = RouteSpec {
        id: "bad",
        max_tokens: 0,
        timeout: Duration::ZERO,
        ..ROUTE
    }
    .validate()
    .unwrap_err();
    assert_eq!(errors.len(), 3);
}

#[test]
fn route_id_matches_the_settings_key_grammar_and_length_bound() {
    for id in [
        "", "x", ".x", "x.", "x..y", "X.y", "x.Y", "1x.y", "x.1y", "x-y.z", "x.é", "x.y\n",
    ] {
        assert!(RouteSpec { id, ..ROUTE }.validate().is_err(), "{id:?}");
    }
    for id in ["a.b", "tasks.summarize_v2", "a0.b1.c_d"] {
        assert!(RouteSpec { id, ..ROUTE }.validate().is_ok(), "{id}");
    }
    let max_id: &'static str = Box::leak(format!("a.{}", "b".repeat(98)).into_boxed_str());
    assert!(
        RouteSpec {
            id: max_id,
            ..ROUTE
        }
        .validate()
        .is_ok()
    );
    let too_long: &'static str = Box::leak(format!("{max_id}b").into_boxed_str());
    assert!(
        RouteSpec {
            id: too_long,
            ..ROUTE
        }
        .validate()
        .is_err()
    );
}

#[test]
fn validation_accepts_boundary_values_and_schema_function_without_executing_it() {
    fn schema() -> schemars::Schema {
        panic!("pure validation must not invoke schema callbacks")
    }
    for (max_tokens, timeout) in [(1, 1), (128_000, 3_600)] {
        assert!(
            RouteSpec {
                max_tokens,
                timeout: Duration::from_secs(timeout),
                output: Output::Json(schema),
                ..ROUTE
            }
            .validate()
            .is_ok()
        );
    }
    assert!(
        RouteSpec {
            on_truncated: OnTruncated::RetryOnce {
                max_tokens: 128_000
            },
            ..ROUTE
        }
        .validate()
        .is_ok()
    );
    assert!(
        RouteSpec {
            model: Model::Haiku5_5,
            fallback: Fallback::None,
            ..ROUTE
        }
        .validate()
        .is_ok()
    );
}

#[test]
fn models_and_efforts_use_the_exact_provider_wire_strings() {
    for (model, id, fallback) in [
        (Model::Opus5_5, "claude-opus-5-5", true),
        (Model::Sonnet5_5, "claude-sonnet-5-5", true),
        (Model::Haiku5_5, "claude-haiku-5-5", false),
    ] {
        assert_eq!(model.id(), id);
        assert_eq!(model.supports_server_fallback(), fallback);
        assert_eq!(model.max_output_tokens(), 128_000);
        assert_eq!(serde_json::to_value(model).unwrap(), json!(id));
        assert_eq!(serde_json::from_value::<Model>(json!(id)).unwrap(), model);
    }
    assert_eq!(Model::default(), Model::Opus5_5);
    for (effort, wire) in [
        (Effort::Low, "low"),
        (Effort::Medium, "medium"),
        (Effort::High, "high"),
        (Effort::XHigh, "xhigh"),
        (Effort::Max, "max"),
    ] {
        assert_eq!(effort.as_str(), wire);
        assert_eq!(serde_json::to_value(effort).unwrap(), json!(wire));
        assert_eq!(
            serde_json::from_value::<Effort>(json!(wire)).unwrap(),
            effort
        );
    }
}

#[test]
fn every_error_has_a_stable_code_and_the_exact_retry_policy() {
    let after = Duration::from_secs(7);
    let cases = [
        (
            AiError::Refused {
                category: Some("provider-canary.example".into()),
            },
            "refused",
            Retry::Never,
        ),
        (
            AiError::Truncated {
                context_window: false,
            },
            "truncated",
            Retry::Never,
        ),
        (
            AiError::Truncated {
                context_window: true,
            },
            "truncated",
            Retry::Never,
        ),
        (
            AiError::SchemaInvalid {
                errors: vec!["input-canary.example".into()],
            },
            "schema_invalid",
            Retry::Never,
        ),
        (
            AiError::RateLimited { retry_after: after },
            "rate_limited",
            Retry::After(after),
        ),
        (
            AiError::Overloaded { retry_after: after },
            "overloaded",
            Retry::After(after),
        ),
        (
            AiError::SpendLimit,
            "spend_limit",
            Retry::After(Duration::from_secs(3_600)),
        ),
        (AiError::Unavailable, "unavailable", Retry::Backoff),
        (AiError::Timeout, "timeout", Retry::Backoff),
        (AiError::InvalidRequest, "invalid_request", Retry::Never),
        (AiError::Auth, "auth", Retry::Never),
        (
            AiError::RouteDisabled,
            "route_disabled",
            Retry::After(Duration::from_secs(300)),
        ),
        (AiError::NotConfigured, "not_configured", Retry::Never),
        (AiError::UnknownRoute, "unknown_route", Retry::Never),
        (
            AiError::ClassNotAllowed {
                class: DataClass::CrmPii,
            },
            "class_not_allowed",
            Retry::Never,
        ),
        (AiError::Residency, "residency", Retry::Never),
        (
            AiError::AlreadyCollected {
                ai_call_id: provenance().ai_call_id,
            },
            "already_collected",
            Retry::Never,
        ),
        (AiError::MissingOriginal, "missing_original", Retry::Never),
        (AiError::Cancelled, "cancelled", Retry::Never),
        (AiError::Internal, "internal", Retry::Never),
    ];
    for (error, code, retry) in cases {
        assert_eq!(error.code(), code);
        assert_eq!(error.retry(), retry);
        assert!(!error.to_string().contains("canary.example"));
        assert!(!format!("{error:?}").contains("canary.example"));
        assert_eq!(
            serde_json::from_value::<AiError>(serde_json::to_value(&error).unwrap()).unwrap(),
            error
        );
    }
}

#[test]
fn stop_reasons_round_trip_unknown_wire_values_and_context_window_exhaustion() {
    for (wire, reason) in [
        ("end_turn", StopReason::EndTurn),
        ("stop_sequence", StopReason::StopSequence),
        ("max_tokens", StopReason::MaxTokens),
        ("tool_use", StopReason::ToolUse),
        ("pause_turn", StopReason::PauseTurn),
        ("refusal", StopReason::Refusal),
        (
            "model_context_window_exceeded",
            StopReason::ModelContextWindowExceeded,
        ),
        ("future_reason", StopReason::Other("future_reason".into())),
    ] {
        assert_eq!(StopReason::from(wire), reason);
        assert_eq!(reason.as_str(), wire);
        assert_eq!(serde_json::to_value(&reason).unwrap(), json!(wire));
        assert_eq!(
            serde_json::from_value::<StopReason>(json!(wire)).unwrap(),
            reason
        );
    }
}

#[test]
fn tool_and_batch_names_enforce_ascii_grammar_and_exact_limits() {
    for name in ["a", "A0_-", &"a".repeat(64)] {
        assert!(valid_tool_name(name));
        assert!(valid_custom_id(name));
    }
    assert!(valid_tool_name(&"a".repeat(128)));
    assert!(!valid_tool_name(&"a".repeat(129)));
    assert!(!valid_custom_id(&"a".repeat(65)));
    for name in ["", "tool.name", "has space", "name\n", "é", "工具", "a/b"] {
        assert!(!valid_tool_name(name), "{name:?}");
        assert!(!valid_custom_id(name), "{name:?}");
    }
    let mut item = BatchItem {
        custom_id: "item_1".into(),
        input: input(),
    };
    assert_eq!(item.validate(), Ok(()));
    item.custom_id = "invalid.item".into();
    assert_eq!(item.validate(), Err(AiError::InvalidRequest));
    let mut tool = ToolDef {
        name: "tasks_read".into(),
        description: "Read a fictional note".into(),
        input_schema: json!({"type":"object"}),
        data_classes: vec![DataClass::CrmPii],
    };
    assert_eq!(tool.validate(), Ok(()));
    tool.name = "tasks.read".into();
    assert_eq!(tool.validate(), Err(AiError::InvalidRequest));
    assert_eq!(tool.data_classes, vec![DataClass::CrmPii]);
    let outcome = ToolOutcome {
        content: "A fictional contact".into(),
        is_error: false,
        data_classes: vec![DataClass::CrmPii],
    };
    assert_eq!(outcome.data_classes, tool.data_classes);
}

#[test]
fn batch_originals_return_owned_inputs_from_slices_and_maps() {
    let items = vec![BatchItem {
        custom_id: "first".into(),
        input: input(),
    }];
    let slice: &[BatchItem] = &items;
    assert_eq!(slice.input("first"), Some(input()));
    assert_eq!(slice.input("missing"), None);
    let erased: &dyn BatchOriginals = &slice;
    assert_eq!(erased.input("first"), Some(input()));
    assert_eq!(items.input("first"), Some(input()));
    let map = HashMap::from([("first".to_owned(), input())]);
    let erased: &dyn BatchOriginals = &map;
    let mut returned = erased.input("first").unwrap();
    returned.variables.clear();
    assert_eq!(erased.input("first"), Some(input()));
    assert_eq!(erased.input("missing"), None);
}
