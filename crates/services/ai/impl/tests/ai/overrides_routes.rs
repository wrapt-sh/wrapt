#![allow(clippy::unwrap_used)]

use crate::g3_support;

use g3_support::{CAPS, ROUTE};
use serde_json::json;
use wrapt_ai::{
    Capabilities,
    metrics::{Metrics, OVERRIDE_REJECTED_TOTAL},
    overrides::{ROUTE_OVERRIDES, RouteOverride, RouteOverrides, effective, route_overrides_spec},
};
use wrapt_ai_api::{AiError, Effort, Fallback, Model, RouteSpec};

#[test]
fn merges_model_effort_and_provider_without_changing_code_spec() {
    let override_ = RouteOverride {
        model: Some(Model::Sonnet5_5),
        effort: Some(Effort::High),
        provider: Some("anthropic".into()),
        disabled: false,
    };
    let result = effective(&ROUTE, Some(&override_), &CAPS, "anthropic").unwrap();
    assert_eq!(result.spec.model, Model::Sonnet5_5);
    assert_eq!(result.spec.effort, Effort::High);
    assert_eq!(result.provider, "anthropic");
    assert_eq!(result.spec.max_tokens, ROUTE.max_tokens);
    assert_eq!(result.spec.prompt, ROUTE.prompt);
    assert_eq!(ROUTE.model, Model::Opus5_5);
    let result = effective(&ROUTE, None, &CAPS, "anthropic").unwrap();
    assert_eq!(result.spec.effort, ROUTE.effort);
}

#[test]
fn invalid_model_override_is_ignored_atomically_and_counted() {
    const SPEC: RouteSpec = RouteSpec {
        id: "tasks.invalid_override",
        fallback: Fallback::ServerDefault,
        ..ROUTE
    };
    let before = Metrics::global()
        .snapshot()
        .override_rejected_total
        .get(SPEC.id)
        .copied()
        .unwrap_or(0);
    let result = effective(
        &SPEC,
        Some(&RouteOverride {
            model: Some(Model::Haiku5_5),
            effort: Some(Effort::High),
            ..RouteOverride::default()
        }),
        &CAPS,
        "anthropic",
    )
    .unwrap();
    assert_eq!(result.spec.model, SPEC.model);
    assert_eq!(result.spec.effort, SPEC.effort);
    assert_eq!(
        Metrics::global().snapshot().override_rejected_total[SPEC.id],
        before + 1
    );
    assert_eq!(OVERRIDE_REJECTED_TOTAL, "ai_override_rejected_total");
}

#[test]
fn unknown_provider_override_falls_back_and_disabled_wins() {
    let override_ = RouteOverride {
        provider: Some("unknown-provider".into()),
        model: Some(Model::Haiku5_5),
        ..RouteOverride::default()
    };
    let result = effective(&ROUTE, Some(&override_), &CAPS, "anthropic").unwrap();
    assert_eq!(result.provider, "anthropic");
    assert_eq!(result.spec.model, ROUTE.model);
    assert!(matches!(
        effective(
            &ROUTE,
            Some(&RouteOverride {
                disabled: true,
                ..override_
            }),
            &CAPS,
            "anthropic"
        ),
        Err(AiError::RouteDisabled)
    ));
}

#[test]
fn provider_checks_apply_to_effective_routes() {
    let route = RouteSpec {
        fallback: Fallback::ServerDefault,
        ..ROUTE
    };
    assert!(effective(&route, None, &Capabilities::default(), "anthropic").is_err());
    assert!(effective(&ROUTE, None, &CAPS, "unknown").is_err());
}

#[test]
fn setting_has_empty_default_admin_metadata_schema_and_a_plain_validator() {
    let spec = route_overrides_spec();
    assert_eq!(ROUTE_OVERRIDES.name(), "ai.route_overrides");
    assert_eq!(ROUTE_OVERRIDES.default_value(), RouteOverrides::default());
    assert_eq!(spec.default_json(), &json!({}));
    assert_eq!(spec.owner(), "ai");
    assert!(spec.admin_only());
    assert!(!spec.description().is_empty());
    let decoded = spec.decode(&json!({"tasks.answer":{"model":"claude-sonnet-5-5","effort":"high","provider":"anthropic"}})).unwrap();
    assert_eq!(
        decoded.downcast::<RouteOverrides>().unwrap().0["tasks.answer"].effort,
        Some(Effort::High)
    );
    assert!(spec.decode(&json!({"tasks.unknown_but_valid":{}})).is_ok());
    for value in [
        json!({"Bad-id":{}}),
        json!({"single":{}}),
        json!({"tasks..answer":{}}),
        json!({"tasks.answer":{"provider":"unknown"}}),
        json!({"tasks.answer":{"prompt":"must_not_override"}}),
        json!({"tasks.answer":{"effort":"invalid"}}),
    ] {
        assert!(spec.decode(&value).is_err());
    }
}

#[test]
fn invalid_override_logs_and_metrics_have_only_safe_route_labels() {
    use std::{
        io::{self, Write},
        sync::{Arc, Mutex},
    };
    #[derive(Clone)]
    struct Writer(Arc<Mutex<Vec<u8>>>);
    impl Write for Writer {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let captured = Arc::new(Mutex::new(Vec::new()));
    let output = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .without_time()
        .with_ansi(false)
        .with_writer(move || Writer(output.clone()))
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        effective(
            &ROUTE,
            Some(&RouteOverride {
                provider: Some("PRIVATE_CANARY".into()),
                ..RouteOverride::default()
            }),
            &CAPS,
            "anthropic",
        )
        .unwrap();
    });
    let text = String::from_utf8(captured.lock().unwrap().clone()).unwrap();
    assert!(text.contains("tasks.answer"));
    assert!(text.contains("ai_override_rejected_total"));
    assert!(text.contains("wrapt_ai::metrics"));
    assert!(!text.contains("PRIVATE_CANARY"));
}
